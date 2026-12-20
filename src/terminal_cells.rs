use std::io;
#[cfg(windows)]
pub struct Utf8Locale;
#[cfg(windows)]
impl Utf8Locale {
    pub fn enter() -> io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn wcwidth(character: libc::wchar_t) -> libc::c_int;
}

// Keep the locale change on the terminal thread. The provider workers and
// process environment retain their own locale.
#[cfg(unix)]
pub struct Utf8Locale {
    locale: libc::locale_t,
    previous: libc::locale_t,
}

#[cfg(unix)]
impl Utf8Locale {
    pub fn enter() -> io::Result<Self> {
        for name in [c"C.UTF-8", c"UTF-8", c"en_US.UTF-8"] {
            let locale = unsafe {
                libc::newlocale(libc::LC_CTYPE_MASK, name.as_ptr(), std::ptr::null_mut())
            };
            if locale.is_null() {
                continue;
            }
            let previous = unsafe { libc::uselocale(locale) };
            if !previous.is_null() {
                return Ok(Self { locale, previous });
            }
            unsafe { libc::freelocale(locale) };
        }
        Err(io::Error::other("could not select a UTF-8 terminal locale"))
    }
}

#[cfg(unix)]
impl Drop for Utf8Locale {
    fn drop(&mut self) {
        unsafe {
            libc::uselocale(self.previous);
            libc::freelocale(self.locale);
        }
    }
}

pub fn width(character: char) -> usize {
    match character {
        #[cfg(windows)]
        ch if !ch.is_ascii() => unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0),
        ' '..='~' => 1,
        ch if ch.is_control() => 0,
        #[cfg(windows)]
        _ => 1,
        // POSIX returns -1 for nonprinting or unassigned scalar values.
        #[cfg(unix)]
        ch => usize::try_from(unsafe { wcwidth(ch as libc::wchar_t) }).unwrap_or(1),
    }
}

pub fn clip(text: &str, limit: usize) -> (String, usize) {
    let mut output = String::new();
    let mut cells = 0;
    for ch in text.chars().filter(|ch| !ch.is_control()) {
        let next = cells + width(ch);
        if next > limit {
            break;
        }
        cells = next;
        output.push(ch);
    }
    (output, cells)
}

pub fn cells(text: &str) -> usize {
    text.chars().map(width).sum()
}

pub fn fit(text: &str, width: usize) -> String {
    if cells(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    clip(text, width - 1).0 + "…"
}

/// Keep the right label aligned when both sides fit.
pub fn pair(left: &str, right: &str, width: usize) -> String {
    let len = cells(right);
    if right.is_empty() || len + 2 >= width {
        return fit(left, width);
    }
    let left = fit(left, width - len - 1);
    format!("{left}{}{right}", " ".repeat(width - cells(&left) - len))
}
