use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn local_time(time: SystemTime) -> io::Result<libc::tm> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::from(duration.as_secs()),
        Err(error) => {
            let duration = error.duration();
            -i128::from(duration.as_secs()) - i128::from(duration.subsec_nanos() != 0)
        }
    };
    let seconds = libc::time_t::try_from(seconds).map_err(io::Error::other)?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // localtime_r initializes the caller-owned result on success.
    #[cfg(windows)]
    {
        let result = unsafe { libc::localtime_s(local.as_mut_ptr(), &seconds) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
    }
    #[cfg(unix)]
    if unsafe { libc::localtime_r(&seconds, local.as_mut_ptr()) }.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { local.assume_init() })
}

fn format_date(local: &libc::tm) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday
    )
}

pub fn date(time: SystemTime) -> io::Result<String> {
    Ok(format_date(&local_time(time)?))
}

pub fn minute(time: SystemTime) -> io::Result<String> {
    let local = local_time(time)?;
    Ok(format!(
        "{} {:02}:{:02}",
        format_date(&local),
        local.tm_hour,
        local.tm_min
    ))
}

pub fn session_stamp(time: SystemTime, now: SystemTime) -> io::Result<String> {
    let local = local_time(time)?;
    let clock = format!("{:02}:{:02}", local.tm_hour, local.tm_min);
    let age = now.duration_since(time).unwrap_or_default().as_secs();
    match age {
        0..86400 => Ok(format!("{clock} today")),
        86400..172800 => Ok(format!("{clock} yesterday")),
        _ => {
            const MONTHS: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            Ok(format!(
                "{:02} {} {clock}",
                local.tm_mday, MONTHS[local.tm_mon as usize]
            ))
        }
    }
}

pub fn completion_clock(finished: Option<SystemTime>, now: SystemTime) -> io::Result<String> {
    let current = local_time(now)?;
    let finished = finished.map(local_time).transpose()?.unwrap_or(current);
    let hours = (finished.tm_hour + 11) % 12 + 1;
    let period = if finished.tm_hour < 12 { "AM" } else { "PM" };
    let time = format!("{hours}:{:02} {period}", finished.tm_min);
    if (finished.tm_year, finished.tm_yday) == (current.tm_year, current.tm_yday) {
        return Ok(time);
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS[finished.tm_mon as usize];
    Ok(format!("{month} {}, {time}", finished.tm_mday))
}
