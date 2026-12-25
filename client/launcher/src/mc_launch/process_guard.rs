use std::io;
use std::process::{Child, Command};

#[cfg(any(windows, target_os = "linux"))]
fn terminate_and_reap(child: &mut Child) -> io::Result<()> {
    if let Err(error) = child.kill() {
        if child.try_wait()?.is_none() {
            return Err(error);
        }
    }
    child.wait()?;
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::Mutex;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    // The launcher alone holds this non-inheritable handle. The OS closes it even on a crash.
    static JOB: Mutex<Option<OwnedHandle>> = Mutex::new(None);

    fn create_job() -> io::Result<OwnedHandle> {
        // SAFETY: Null arguments request an unnamed job with default security attributes.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a new handle owned by this process.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: The handle is live and the pointer and size describe the requested structure.
        let configured = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        if configured == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub(crate) fn spawn(mut command: Command) -> io::Result<Child> {
        let mut slot = JOB
            .lock()
            .map_err(|_| io::Error::other("游戏进程组不可用"))?;
        if slot.is_none() {
            *slot = Some(create_job()?);
        }
        let job = slot.as_ref().unwrap();
        let mut child = command.spawn()?;
        // SAFETY: Both handles stay live through the call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            if let Err(cleanup) = terminate_and_reap(&mut child) {
                return Err(io::Error::other(format!(
                    "绑定游戏进程组失败: {error}，回收失败: {cleanup}"
                )));
            }
            return Err(error);
        }
        Ok(child)
    }

    #[test]
    fn game_belongs_to_launcher_job() {
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;

        let mut command = Command::new("ping.exe");
        command
            .args(["-n", "5", "127.0.0.1"])
            .stdout(std::process::Stdio::null());
        let mut child = spawn(command).unwrap();
        let mut member = 0;
        let job = JOB.lock().unwrap();
        // SAFETY: Both handles are live and member is a writable BOOL.
        let result = unsafe {
            IsProcessInJob(
                child.as_raw_handle(),
                job.as_ref().unwrap().as_raw_handle(),
                &mut member,
            )
        };
        terminate_and_reap(&mut child).unwrap();
        assert_ne!(result, 0);
        assert_ne!(member, 0);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        use std::time::Duration;
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            CREATE_SUSPENDED, OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            TerminateProcess, WaitForSingleObject,
        };

        const FIXTURE: &str = "RDI_PROCESS_GUARD_FIXTURE";

        fn fixture(name: &str) -> Command {
            let module = module_path!().split_once("::").unwrap().1;
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--ignored",
                    "--exact",
                    &format!("{module}::{name}"),
                    "--nocapture",
                ])
                .env(FIXTURE, name)
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            command
        }

        #[test]
        #[ignore = "child process fixture"]
        fn blocked_game() {
            if std::env::var(FIXTURE).as_deref() == Ok("blocked_game") {
                // No Core or shutdown hook. Bound the lifetime even if the protection fails.
                std::thread::sleep(Duration::from_secs(30));
            }
        }

        #[test]
        #[ignore = "child process fixture"]
        fn launcher() {
            if std::env::var(FIXTURE).as_deref() != Ok("launcher") {
                return;
            }
            let mut first = spawn(fixture("blocked_game")).unwrap();
            let mut suspended = fixture("blocked_game");
            suspended.creation_flags(CREATE_SUSPENDED);
            let second = spawn(suspended).unwrap();
            println!("games {} {}", first.id(), second.id());
            let mut input = std::io::stdin().lock();
            let mut command = [0];
            if input.read_exact(&mut command).is_ok() && command == [b's'] {
                terminate_and_reap(&mut first).unwrap();
                let _ = input.read_exact(&mut command);
            }
            // Return normally with the remaining game running. Only job closure should stop it.
        }

        struct Launcher(Child);

        impl Drop for Launcher {
            fn drop(&mut self) {
                let _ = terminate_and_reap(&mut self.0);
            }
        }

        struct Game(OwnedHandle);

        impl Drop for Game {
            fn drop(&mut self) {
                // SAFETY: Only a live, owned fixture handle can reach this cleanup.
                unsafe {
                    if WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_TIMEOUT {
                        TerminateProcess(self.0.as_raw_handle(), 1);
                        WaitForSingleObject(self.0.as_raw_handle(), 5000);
                    }
                }
            }
        }

        fn observe(pid: u32) -> Game {
            // SAFETY: The fixture reports its own direct children while both are still alive.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
            assert!(!handle.is_null(), "{}", io::Error::last_os_error());
            // SAFETY: OpenProcess returned an owned process handle.
            Game(unsafe { OwnedHandle::from_raw_handle(handle) })
        }

        fn start_launcher() -> (Launcher, [Game; 2]) {
            let mut host = Launcher(
                fixture("launcher")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let stdout = host.0.stdout.take().unwrap();
            let (send, receive) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(ids) = line.strip_prefix("games ") {
                        let _ = send.send(ids.to_owned());
                    }
                }
            });
            let ids = receive.recv_timeout(Duration::from_secs(5)).unwrap();
            let (first, second) = ids.split_once(' ').unwrap();
            let games = [
                observe(first.parse().unwrap()),
                observe(second.parse().unwrap()),
            ];
            (host, games)
        }

        fn assert_running(game: &Game) {
            // SAFETY: The owned handle remains live through the nonblocking wait.
            assert_eq!(
                unsafe { WaitForSingleObject(game.0.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
        }

        fn assert_exited(game: &Game) {
            // SAFETY: The owned handle remains live through the bounded wait.
            assert_eq!(
                unsafe { WaitForSingleObject(game.0.as_raw_handle(), 5000) },
                WAIT_OBJECT_0
            );
        }

        #[test]
        fn launcher_exit_reaps_only_its_games() {
            let (mut normal, [first, second]) = start_launcher();
            let (mut crash, other_games) = start_launcher();
            assert_running(&first);
            assert_running(&second);
            normal.0.stdin.as_mut().unwrap().write_all(b"s").unwrap();
            assert_exited(&first);
            assert_running(&second);
            drop(normal.0.stdin.take());
            assert!(normal.0.wait().unwrap().success());
            assert_exited(&second);
            for game in &other_games {
                assert_running(game);
            }
            crash.0.kill().unwrap();
            assert!(!crash.0.wait().unwrap().success());
            for game in &other_games {
                assert_exited(game);
            }
        }
    }
}

#[cfg(windows)]
pub(super) use windows::spawn;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::sync::{Mutex, mpsc};

    type Request = (Command, mpsc::SyncSender<io::Result<Child>>);
    static SPAWNER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);

    // PDEATHSIG follows the creating thread. Keep this thread alive until process exit.
    fn start_spawner() -> io::Result<mpsc::Sender<Request>> {
        let (send, receive) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("mc-spawner".into())
            .spawn(move || {
                for (mut command, reply) in receive {
                    let result = command.spawn();
                    drop(command);
                    if let Err(mpsc::SendError(Ok(mut child))) = reply.send(result) {
                        if let Err(error) = terminate_and_reap(&mut child) {
                            tracing::warn!(%error, "回收游戏进程失败");
                        }
                    }
                }
            })?;
        Ok(send)
    }

    pub(crate) fn spawn(mut command: Command) -> io::Result<Child> {
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: The child hook uses only system calls and OS errors, without locks or allocation.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // The launcher may have exited between fork and prctl.
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let (reply, result) = mpsc::sync_channel(0);
        let mut slot = SPAWNER
            .lock()
            .map_err(|_| io::Error::other("游戏启动线程不可用"))?;
        if slot.is_none() {
            *slot = Some(start_spawner()?);
        }
        slot.as_ref()
            .unwrap()
            .send((command, reply))
            .map_err(|_| io::Error::other("游戏启动线程已退出"))?;
        drop(slot);
        result
            .recv()
            .map_err(|_| io::Error::other("游戏启动线程已退出"))?
    }

    #[test]
    fn game_survives_caller_thread_exit() {
        let mut child = std::thread::spawn(|| {
            let mut command = Command::new("/bin/sleep");
            command.arg("30");
            spawn(command).unwrap()
        })
        .join()
        .unwrap();
        let status = child.try_wait().unwrap();
        terminate_and_reap(&mut child).unwrap();
        assert!(status.is_none());
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::spawn;

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn spawn(mut command: Command) -> io::Result<Child> {
    // On macOS, the Java client monitors the launcher PID and start time after startup.
    command.spawn()
}
