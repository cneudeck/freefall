# T3 Code status for Windows

Ask Freefall to "run t3-status" to get a count of project threads, running
threads and running threads on the default Codex provider. This uses the
T3 desktop CLI. Standalone Codex sessions and custom provider IDs are
outside the Codex count.

From the repository root with Node.js 20+ and T3 Code installed, replace
the example path with a directory in a registered T3 project.

```powershell
node --test contrib/t3/status.test.cjs
node contrib/t3/status.cjs "C:\Projects\Example"
node contrib/t3/configure.cjs "C:\Projects\Example"
.\target\debug\freefall.exe --mode windows --bar --config .\freefall-t3.toml
```

The generator creates a separate local profile and refuses to overwrite
an existing file. It records absolute paths. Regenerate after moving the
checkout or edit the paths in the profile. For a release build use
target\release instead. Keep the overlay enabled.

Freefall can run this action automatically during a live session. Only
enable it from a trusted checkout. The helper reads thread metadata locally
and returns aggregate counts to the outgoing video. It never submits a
prompt or starts an agent. Freefall still shares your screen when connected.
If the action reports unavailable, run the second command above and check
that T3 Code is running. The helper limits CLI execution to 2.2 seconds
to fit Freefall's three-second action deadline.
