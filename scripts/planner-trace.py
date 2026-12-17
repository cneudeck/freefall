#!/usr/bin/env python3
"""Follow parent messages, delivery receipts and operator reports in a Freefall trace."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Iterable, Iterator
from itertools import pairwise


def report(text: str) -> str:
    if not isinstance(text, str):
        return ""
    text = text.strip()
    return (
        text.removeprefix("[To Planner]").strip()
        if text.startswith("[To Planner]")
        else ""
    )


def transcript(lines: Iterable[str], reviews: bool) -> Iterator[str]:
    origin = None
    sent = {}
    ink = {}
    for line in lines:
        row = json.loads(line)
        now, event = row["ts"], row["event"]
        if origin is None or row["dir"] == "start":
            origin = now
            sent.clear()
            ink.clear()
        if not isinstance(event, dict):
            continue
        kind = event.get("type")
        stamp = f"{now - origin:7.2f}s"
        if kind == "input.text.append" and row["dir"] == "out":
            text = event["text"]
            if text.startswith("[Planner] "):
                sent[event["event_id"]] = now
                yield f"{stamp}  Parent   {text.removeprefix('[Planner] ')}"
        elif kind == "input.accepted":
            start = sent.pop(event.get("client_event_id"), None)
            if start is not None:
                yield f"{stamp}  Receipt  {1000 * (now - start):.0f} ms for message at {start - origin:.2f}s"
        elif kind == "computer.label.updated":
            text = event.get("title") or event.get("text") or event.get("label") or ""
            if message := report(text):
                yield f"{stamp}  Skydive  {message}"
        elif kind == "computer.commands":
            for update in event.get("updates", []):
                cmd = update.get("command") or {}
                if (
                    update.get("op") == "ready"
                    and cmd.get("type") == "computer.ink"
                    and cmd.get("tool") == "text1"
                    and (message := report(cmd.get("text", "")))
                ):
                    ink[update["command_id"]] = message
        elif kind == "computer.command.results":
            for result in event["results"]:
                message = ink.pop(result["command_id"], None)
                if message and result["status"] == "succeeded":
                    yield f"{stamp}  Skydive  {message}"
        elif kind == "planner.review" and reviews:
            applied = event.get("applied", True)
            note = event["tool"] if applied else f"{event['tool']} (skipped)"
            if event["tool"] in {"ask_user", "finish_task"} and applied:
                note += " · " + event["text"]
            yield f"{stamp}  Review   {event['elapsed_ms'] / 1000:.2f}s · {note}"
        elif kind == "planner.tool" and reviews:
            detail = (
                event.get("query") or event.get("tool") or event.get("status") or ""
            )
            yield f"{stamp}  Tool     {event['kind']} {detail}".rstrip()


def summaries(lines: Iterable[str]) -> Iterator[str]:
    """Count completed inputs, using session-relative result times for review overlap."""

    def summary() -> str:
        zero = start if origin is None else origin
        seconds = max(0, end - zero)
        times = sorted(inputs.values())
        overlap = sum(any(a <= zero + t <= b for a, b in reviews) for t in times)
        return json.dumps(
            {
                "seconds": round(seconds, 3),
                "inputs": len(times),
                "input_apm": round(len(times) * 60 / seconds, 2) if seconds else None,
                "longest_gap_seconds": round(
                    max(b - a for a, b in pairwise([0, *times, seconds])), 3
                ),
                "reviews": len(reviews),
                "inputs_during_reviews": overlap,
                "sent": len(sent),
                "acknowledged": len(accepted),
            }
        )

    start = None
    for line in lines:
        row = json.loads(line)
        now, event = row["ts"], row["event"]
        if row["dir"] == "start":
            if start is not None:
                yield summary()
            start = now
            origin = None
            commands = set()
            inputs = {}
            reviews = []
            sent, accepted = set(), set()
        if start is None:
            continue
        end = now
        if row["dir"] == "end":
            yield summary()
            start = None
            continue
        if not isinstance(event, dict):
            continue
        kind = event.get("type")
        if kind == "computer.commands":
            for update in event["updates"]:
                if update["op"] == "ready" and update["command"]["type"] in {
                    "computer.click",
                    "computer.drag",
                    "computer.press",
                    "computer.hold",
                }:
                    commands.add(update["command_id"])
        elif kind == "computer.command.results":
            for result in event["results"]:
                at = result["timestamp"] / 1e6
                origin = min(origin, now - at) if origin is not None else now - at
                key = result["command_id"]
                if key in commands and result["status"] == "succeeded":
                    inputs.setdefault(key, at)
        elif kind == "planner.review":
            reviews.append((now - event["elapsed_ms"] / 1000, now))
        elif kind == "input.text.append" and event["text"].startswith("[Planner] "):
            sent.add(event["event_id"])
        elif kind == "input.accepted" and event["client_event_id"] in sent:
            accepted.add(event["client_event_id"])
    if start is not None:
        yield summary()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "trace",
        nargs="?",
        type=argparse.FileType("r", encoding="utf-8"),
        default=sys.stdin,
    )
    output = parser.add_mutually_exclusive_group()
    output.add_argument(
        "--reviews",
        action="store_true",
        help="Show decisions, timing and local tool activity",
    )
    output.add_argument(
        "--stats",
        action="store_true",
        help="Print one JSON summary per session, including input APM and review overlap",
    )
    args = parser.parse_args()
    rows = summaries(args.trace) if args.stats else transcript(args.trace, args.reviews)
    for line in rows:
        print("".join(c if c.isprintable() else " " for c in line), flush=True)


if __name__ == "__main__":
    main()
