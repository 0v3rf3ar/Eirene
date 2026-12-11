use std::io;
use std::process::{Child, ExitStatus};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Default)]
pub struct Cancellation {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    cancelled: bool,
    child: Option<Child>,
}

impl Cancellation {
    #[cfg(unix)]
    pub fn cancel(&self) {
        let mut state = self.state.lock().unwrap();
        state.cancelled = true;
        if let Some(child) = &mut state.child {
            let _ = child.kill();
        }
    }

    pub fn check(&self) -> io::Result<()> {
        if self.state.lock().unwrap().cancelled {
            Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"))
        } else {
            Ok(())
        }
    }

    pub fn run<T>(
        &self,
        child: Child,
        read: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<(io::Result<T>, ExitStatus)> {
        {
            let mut state = self.state.lock().unwrap();
            let mut child = child;
            if state.cancelled {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
            }
            state.child = Some(child);
        }

        let result = read();
        if result.is_err()
            && let Some(child) = &mut self.state.lock().unwrap().child
        {
            let _ = child.kill();
        }
        let status = loop {
            {
                let mut state = self.state.lock().unwrap();
                let status = state
                    .child
                    .as_mut()
                    .expect("transfer owns a child")
                    .try_wait();
                match status {
                    Ok(None) => {}
                    result => {
                        state.child.take();
                        break result?.expect("child has exited");
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.check()?;
        Ok((result, status))
    }
}
