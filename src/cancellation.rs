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
    recall: bool,
    recalled: bool,
    child: Option<Child>,
    steering: Vec<String>,
    delivered: Vec<String>,
}

impl Cancellation {
    #[cfg(unix)]
    pub fn steer(&self, text: String) {
        self.state.lock().unwrap().steering.push(text);
    }

    pub fn has_steering(&self) -> bool {
        !self.state.lock().unwrap().steering.is_empty()
    }

    pub fn take_steering(&self) -> Vec<String> {
        let mut state = self.state.lock().unwrap();
        let pending = std::mem::take(&mut state.steering);
        state.delivered.extend(pending.iter().cloned());
        pending
    }

    pub fn delivered(&self) -> Vec<String> {
        self.state.lock().unwrap().delivered.clone()
    }

    #[cfg(unix)]
    pub fn cancel(&self) {
        self.stop(false);
    }

    #[cfg(unix)]
    pub fn escape(&self) {
        self.stop(true);
    }

    #[cfg(unix)]
    fn stop(&self, recall: bool) {
        let mut state = self.state.lock().unwrap();
        if !state.cancelled {
            state.recall = recall;
        }
        state.cancelled = true;
        if let Some(child) = &mut state.child {
            let _ = child.kill();
        }
    }

    pub fn recall_requested(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.recall && state.delivered.is_empty()
    }

    pub fn mark_recalled(&self) {
        self.state.lock().unwrap().recalled = true;
    }

    #[cfg(unix)]
    pub fn recalled(&self) -> bool {
        self.state.lock().unwrap().recalled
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
