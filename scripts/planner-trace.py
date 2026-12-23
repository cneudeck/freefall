#!/usr/bin/env python3
"""Follow parent messages, delivery receipts and operator reports in a Freefall trace."""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Iterable, Iterator
from itertools import pairwise

IDLE_SECONDS = 2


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
    nudges = set()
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
        if kind == "planner.nudge":
            nudges.add(event["sent_event_id"])
        elif kind == "input.text.append" and row["dir"] == "out":
            text = event["text"]
            if event["event_id"] in nudges:
                if reviews:
                    yield f"{stamp}  Nudge    Skydive went quiet"
            elif text.startswith("[Planner] "):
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
            reason = event.get("discarded_reason")
            suffix = f" (skipped: {reason})" if reason else " (skipped)"
            note = event["tool"] if applied else f"{event['tool']}{suffix}"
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

    def percentile(values: list[float], pct: float) -> float | None:
        if not values:
            return None
        ordered = sorted(values)
        idx = min(len(ordered) - 1, int(len(ordered) * pct))
        return round(ordered[idx], 3)

    def summary() -> str:
        zero = start if origin is None else origin
        seconds = max(0, end - zero)
        times = sorted(inputs.values())
        overlap = sum(any(a <= zero + t <= b for a, b in reviews) for t in times)
        dispatch_gaps = [b - a for a, b in pairwise(sent_times)]
        gaps = [b - a for a, b in pairwise([0, *times, seconds])]
        idle = sum(gap for gap in gaps if gap > IDLE_SECONDS)
        return json.dumps(
            {
                "seconds": round(seconds, 3),
                "inputs": len(times),
                "input_apm": round(len(times) * 60 / seconds, 2) if seconds else None,
                "longest_gap_seconds": round(max(gaps), 3),
                "idle_percent": round(100 * idle / seconds, 1) if seconds else None,
                "nudges": len(nudges),
                "reviews": len(reviews),
                "review_p50_seconds": percentile(review_durs, 0.5),
                "review_p90_seconds": percentile(review_durs, 0.9),
                "inputs_during_reviews": overlap,
                "sent": len(sent),
                "acknowledged": len(accepted),
                "discarded_reviews": discarded,
                "discarded_by_reason": discarded_by_reason,
                "median_dispatch_gap_seconds": percentile(dispatch_gaps, 0.5),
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
            review_durs = []
            discarded = 0
            discarded_by_reason: dict[str, int] = {}
            sent, accepted = set(), set()
            sent_times = []
            nudges = set()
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
            dur = event["elapsed_ms"] / 1000
            reviews.append((now - dur, now))
            review_durs.append(dur)
            if not event.get("applied", True):
                discarded += 1
                reason = event.get("discarded_reason") or "unspecified"
                discarded_by_reason[reason] = discarded_by_reason.get(reason, 0) + 1
        elif kind == "planner.nudge":
            nudges.add(event["sent_event_id"])
        elif (
            kind == "input.text.append"
            and event["text"].startswith("[Planner] ")
            and event["event_id"] not in nudges
        ):
            sent.add(event["event_id"])
            sent_times.append(now)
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
