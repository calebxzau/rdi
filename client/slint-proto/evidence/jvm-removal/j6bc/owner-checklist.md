# GJ6bc owner checklist (second run, 2026-11-26)

Everything now runs against the real local master. It was restarted 2026-11-26 10:32 with the
J6b+J6c code (minimized `cmd` window, log `%TEMP%\rdi-master-run.log`) and serves the test
releases 6.9.0-6.9.6 from `server\master\run\client-libs\launcher`, synced from the test mirror
`%TEMP%\rdi-j6bc-live\mirror2\launcher`. These test versions are only on the local master.

Test install: `%TEMP%\rdi-j6bc-live\install4`, at 6.9.5 with the final launcher build (`exe-f`);
nobody has started it yet. Do not point your own launcher install at the local master: it would
install 6.9.x and then skip real 6.8.x releases as older.

In a pwsh window:

```powershell
$w = "$env:TEMP\rdi-j6bc-live"
$env:RDI_PROTO_SERVER = 'http://127.0.0.1:65231'
Copy-Item "$w\install4" "$w\install5" -Recurse   # a second copy for 取消
```

## Restart dialog

- [ ] `Start-Process "$w\install4\start.exe" -WorkingDirectory "$w\install4"`: the task list shows
      更新启动器, then the dialog 「启动器已更新到6.9.6，重启后生效。现在重启吗？」.
- [ ] 「立即重启」 closes the launcher and opens the new one, without a second dialog.
- [ ] Same with `install5`, then 「取消」: the dialog goes and the launcher keeps working.

## A game running during an update

Only room games of 1.20.1 Forge or 1.21.1 NeoForge load the game runtime jars, so this needs a
room game and a login to the local master in `install4`. Closing the window ends the game (it
asks first), so the launcher is ended by force instead, like a crash; the next launcher takes
the game back.

- [ ] In `install4` (now 6.9.6), log in and start a room game.
- [ ] With the game running: `Get-Process | ? Path -eq "$w\install4\start.exe" | Stop-Process -Force`.
      The game process keeps running. Its room connection runs inside the launcher, so the game
      may lose the server until the next launcher reconnects it; that is not part of this check.
- [ ] `& "$w\publish-697.ps1"` (6.9.7: catalog changed, `kotlinx-serialization-core` changed).
- [ ] Start `install4` again: the game shows as running, no dialog, a toast
      「启动器已更新到6.9.7，下次启动时生效」. The game keeps running.
- [ ] Quit the game and start it again from the launcher. The new launch uses the 6.9.7 jar:
      `(Select-String "$w\install4\logs\launcher.log" -Pattern 'Launch Command' | Select-Object -Last 1).Line -match '04d0b6996a'`
      gives `True` (the 6.9.6 jar was `c1905c9bf7`).

## Afterwards

The local master keeps serving the test releases until `server\master\run\client-libs\launcher`
is moved away. Tell me and I move it to `DEL/`.
