//! Hold a named kernel object for the entire application lifetime. Acquisition
//! is atomic across processes and happens before Tauri creates any resources.
use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

// Stable across executable names, install paths and application versions.
// Local keeps independent Windows login sessions from blocking each other.
const INSTANCE_NAME: &str = r"Local\com.yghf.win-control-center.single-instance";

pub struct InstanceGuard(HANDLE);

impl InstanceGuard {
    pub fn acquire() -> Result<Option<Self>> {
        Self::acquire_named(INSTANCE_NAME)
    }

    fn acquire_named(name: &str) -> Result<Option<Self>> {
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            // No mutex ownership is required: existence of the open handle is
            // the lock. Windows closes it even if the process is terminated.
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr()))?;
            // Read immediately, before another Windows call changes last error.
            let already_exists = GetLastError()
                .is_err_and(|error| error.code() == ERROR_ALREADY_EXISTS.to_hresult());
            let guard = Self(handle);
            if already_exists {
                drop(guard);
                Ok(None)
            } else {
                Ok(Some(guard))
            }
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    fn name(suffix: &str) -> String {
        format!(
            r"Local\win-control-center.test.{}.{suffix}",
            std::process::id()
        )
    }

    #[test]
    fn duplicate_is_rejected_and_clean_exit_allows_restart() {
        let name = name("clean-exit");
        let first = InstanceGuard::acquire_named(&name).unwrap().unwrap();
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_none());
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_none());
        drop(first);
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_some());
    }

    // The subprocess runs only this test with a unique test-specific mutex name.
    // A regular test invocation performs no work and never takes the app lock.
    #[test]
    fn child_process_helper() {
        let Ok(name) = std::env::var("WCC_TEST_INSTANCE_NAME") else {
            return;
        };
        let _guard = InstanceGuard::acquire_named(&name).unwrap().unwrap();
        println!("INSTANCE_READY");
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }

    struct TestChild(Child);
    impl Drop for TestChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn second_process_is_rejected_and_crash_releases_lock() {
        let name = name("process-exit");
        let mut child = TestChild(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "single_instance::tests::child_process_helper",
                    "--nocapture",
                ])
                .env("WCC_TEST_INSTANCE_NAME", &name)
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        let (ready, received) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if line == "INSTANCE_READY" {
                    let _ = ready.send(());
                    break;
                }
            }
        });
        received
            .recv_timeout(Duration::from_secs(10))
            .expect("child acquired mutex");
        reader.join().unwrap();
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_none());
        // Force termination, without dropping the child's guard normally.
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(InstanceGuard::acquire_named(&name).unwrap().is_some());
    }
}
