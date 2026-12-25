# T3 Code and Codex actions for Windows

Two actions per project, using the T3 desktop CLI:

- "Check t3-status planmark" counts project threads, running threads and
  running threads on the default Codex provider, and gives the state of the
  latest voice task. It never shows titles, prompts or replies.
- "Have Codex fix the failing build in planmark" starts a Codex thread in that
  project once you approve the exact text in Freefall.

From the repository root with Node.js 20+ and T3 Code installed, pass a Codex
model ID and one or more registered T3 project directories.

```powershell
node --test contrib/t3/status.test.cjs
node contrib/t3/configure.cjs gpt-6.3-astra "C:\Projects\Example"
.\target\release\freefall.exe --mode windows --bar --config .\freefall-t3.toml
```

The generator creates a separate local profile and refuses to overwrite an
existing file. It records absolute paths. Regenerate after moving the checkout.
Keep the overlay enabled.

## Agents pane

Expand the bar and open **Agents** to see threads from every configured project
that are running, waiting for you, or finished or failed in the last day. The
tab counts running agents and turns amber when one needs you. **Open** shows
the thread on app.t3.codes. Subagents, idle threads and stopped runs are left out.

The bar shows a status and Windows shows a notification when an agent finishes,
fails or needs you. Freefall checks every 10 seconds while an agent is busy and
every 60 seconds otherwise, so an alert can arrive that late.

Skydive can see the bar and notifications while connected. Titles are hidden
then, and never appear in alerts. Project names, providers and states do appear.

## What approval covers

T3 starts these threads in its default access mode, normally **full access**,
in the project folder. The agent can edit files and run commands without asking
again, so read the prompt before you press Allow. Skydive writes the text from
what it hears and sees. Text on the screen could influence it.

Freefall blocks all other Skydive commands while the prompt is open. Denying,
ignoring or running without the bar, `--interactive` or `--ui` starts nothing.
The approved text goes to T3 on standard input after a "Voice task: " prefix
and is never part of a command line.

Freefall shares project folder names, action output and your screen with OpenAI
while connected. If T3 does not confirm a start, look in T3 Code before trying
again, because the task may already be running.
