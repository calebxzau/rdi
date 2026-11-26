# GJ6d owner checklist (2026-11-26)

`%TEMP%\rdi-j6d\compose3` is a Compose 6.7.15 folder right after Compose replaced `start.exe`
with the Slint launcher 6.8.0: `lib/`, Compose's data, the saved test account 11111, no
`runtime/`. Nobody has started it yet. The local master runs and serves 6.8.0 on `/update2`.

In a pwsh window:

```powershell
$w = "$env:TEMP\rdi-j6d"
$env:RDI_PROTO_SERVER = 'http://127.0.0.1:65231'
Start-Process "$w\compose3\start.exe" -ArgumentList '--debug' -WorkingDirectory "$w\compose3"
```

## First start of a moved Compose player

- [ ] The task list shows 更新启动器, then the dialog 「启动器已更新」 with
      「游戏运行库已下载完成，重启启动器后生效。现在重启吗？」.
- [ ] 「立即重启」 closes the launcher and opens it again without a dialog. The second start uses
      DXC: `(Select-String "$w\compose3\logs\launcher.log" -Pattern 'compiler=').Line` shows
      `dxc` on the last line.
- [ ] The saved account 11111 from Compose is offered at login.

## Room game

- [ ] A 1.20.1 Forge or 1.21.1 NeoForge room game starts from this folder. On the local master
      that needs a room the account can play and a running game node. Alternatively close the
      launcher, start it again without `RDI_PROTO_SERVER` and play a room on the real server with
      your own account (its update check then fails quietly, `runtime/` is already full).

## Decisions

- [x] F1: when a game launch finds the game runtime missing, start the update check again and say
      「缺少游戏运行库，正在重新下载，请稍后再试」? → owner 2026-11-26: the current text is acceptable, no change
- [x] F2: accept that Compose and the new launcher can run side by side on one folder?
      → owner 2026-11-26: accepted

## Afterwards

Tell me and I move `server\master\run\client-libs\launcher` (6.8.0 test publish) to `DEL/`.
`%TEMP%\rdi-j6d` holds the test password in its `local_credentials.json` files; if you logged in
with your own account on the real server, `compose3` holds that too.
