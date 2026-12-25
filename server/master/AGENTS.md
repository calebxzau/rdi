# Master

Follow the repository AGENTS.md. Run tests that change data only against a local master.

## Server-side Modpack changes

Whenever an agent changes Modpack server-side logic, run the focused
`modpackServiceTest` task from `server/master` through Windows `pwsh.exe` and the
module-local wrapper.

```powershell
.\gradlew.bat modpackServiceTest --no-daemon -x :net:compileTestKotlin
```

If the task cannot run, report the exact blocker and do not claim that
ModpackService validation passed.
