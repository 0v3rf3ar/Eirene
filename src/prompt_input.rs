use std::io::{self, IsTerminal, Read};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const LIMIT: usize = 4 * 1024 * 1024;
const WAIT: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub enum InputError {
    TooLarge,
    Empty,
}

impl std::fmt::Display for InputError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::TooLarge => "piped input is larger than 4 MB",
            Self::Empty => "the prompt is empty",
        })
    }
}

impl std::error::Error for InputError {}

pub fn read(prompt: String) -> Result<String, Box<dyn std::error::Error>> {
    if prompt != "-" && (prompt.starts_with('/') || io::stdin().is_terminal()) {
        return Ok(merge(prompt, &[])?);
    }

    let (began, wait_for_first_read) = mpsc::channel();
    let reader = thread::Builder::new()
        .name("eirene-stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut chunk = [0; 65536];
            let first_read = stdin.read(&mut chunk).unwrap_or(0);
            let _ = began.send(());
            let mut data = chunk[..first_read].to_vec();
            if first_read != 0 {
                let _ = stdin
                    .take((LIMIT + 1 - first_read) as u64)
                    .read_to_end(&mut data);
            }
            data
        })?;
    if prompt != "-" && wait_for_first_read.recv_timeout(WAIT).is_err() {
        return Ok(merge(prompt, &[])?);
    }
    let data = reader
        .join()
        .map_err(|_| io::Error::other("stdin reader failed"))?;
    Ok(merge(prompt, &data)?)
}

fn merge(prompt: String, data: &[u8]) -> Result<String, InputError> {
    if data.len() > LIMIT {
        return Err(InputError::TooLarge);
    }
    let data = String::from_utf8_lossy(data);
    let prompt = if prompt == "-" {
        data.trim().into()
    } else if data.trim().is_empty() {
        prompt
    } else {
        format!("{prompt}\n\n<stdin>\n{}\n</stdin>", data.trim_end())
    };
    if prompt.trim().is_empty() {
        return Err(InputError::Empty);
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use super::{InputError, LIMIT, merge};

    #[test]
    fn merges_piped_input_or_uses_it_as_the_whole_prompt() {
        assert_eq!(merge("-".into(), b" hello\n").unwrap(), "hello");
        assert_eq!(
            merge("Summarize".into(), b"notes\n").unwrap(),
            "Summarize\n\n<stdin>\nnotes\n</stdin>"
        );
        assert!(matches!(merge("-".into(), b"\n"), Err(InputError::Empty)));
        assert!(matches!(
            merge("hello".into(), &vec![0; LIMIT + 1]),
            Err(InputError::TooLarge)
        ));
    }
}
