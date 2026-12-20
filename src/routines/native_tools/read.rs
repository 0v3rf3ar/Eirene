//! Bounded, one-based pages. Offsets have already been converted to a
//! zero-based index by agent_loop::dispatch for legacy internal consumers.
#[cfg(windows)]
use super::files::FileType;
use super::{File, Value, error, files, io, json};
#[cfg(unix)]
use rustix::fs::FileType;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

const MAX_BYTES: usize = 50 * 1024;
const MAX_LINES: usize = 2_000;

fn continuation(output: &mut String, offset: u64) {
    output.push_str(&format!("\n[More content. Continue at offset {offset}.]"));
}

pub(super) fn page(
    file: File,
    params: &Value,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<String> {
    check()?;
    let limit = params["limit"]
        .as_u64()
        .unwrap_or(MAX_LINES as u64)
        .clamp(1, MAX_LINES as u64) as usize;
    let pattern = params["pattern"]
        .as_str()
        .map(regex::Regex::new)
        .transpose()
        .map_err(|err| error(format!("Invalid line filter: {err}")))?;
    let mut offset = params["offset"].as_u64().unwrap_or(0);
    let kind = file.metadata()?.file_type();
    if kind.is_dir() {
        let entries = files::entries(&file, check)?;
        let names = entries
            .into_iter()
            .map(|(name, kind)| {
                let mut name = name.to_string_lossy().into_owned();
                if kind == FileType::Directory {
                    name.push('/');
                }
                name
            })
            .filter(|name| pattern.as_ref().is_none_or(|p| p.is_match(name)))
            .collect::<Vec<_>>();
        let start = if params["tail"] == true {
            names.len().saturating_sub(limit)
        } else {
            offset.min(names.len() as u64) as usize
        };
        if start >= names.len() {
            return Ok(format!(
                "[No entries in range. {} entries total.]",
                names.len()
            ));
        }
        let mut output = String::new();
        for (index, name) in names.iter().enumerate().skip(start) {
            if index - start >= limit || output.len() + name.len() + 1 > MAX_BYTES {
                continuation(&mut output, index as u64 + 1);
                break;
            }
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(name);
        }
        return Ok(output);
    }
    if !kind.is_file() {
        return Err(error("Expected a text file or directory"));
    }

    let mut reader = BufReader::new(file);
    if params["tail"] == true {
        // Count lines for absolute numbering, keeping just the last page's
        // byte positions. Seeking to the page avoids a second full scan.
        let mut starts = std::collections::VecDeque::with_capacity(limit);
        let (mut position, mut count) = (0u64, 0u64);
        loop {
            let bytes = skip_line(&mut reader, &check)?;
            if bytes == 0 {
                break;
            }
            if starts.len() == limit {
                starts.pop_front();
            }
            starts.push_back(position);
            position += bytes;
            count += 1;
        }
        offset = count.saturating_sub(limit as u64);
        reader.seek(SeekFrom::Start(starts.front().copied().unwrap_or(0)))?;
    } else {
        for index in 0..offset {
            if skip_line(&mut reader, &check)? == 0 {
                return Ok(format!(
                    "[Offset {} is past the end of the file ({index} lines).]",
                    offset + 1
                ));
            }
        }
    }
    let mut output = String::new();
    let mut bytes = Vec::new();
    let mut matched = 0;
    loop {
        check()?;
        if matched >= limit {
            if !reader.fill_buf()?.is_empty() {
                continuation(&mut output, offset + 1);
            }
            break;
        }
        bytes.clear();
        let size = reader
            .by_ref()
            .take(MAX_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if size == 0 {
            break;
        }
        if bytes.contains(&0) {
            return Err(error(
                "Binary file. Use read_image for a supported image when available.",
            ));
        }
        offset += 1;
        let oversized = size > MAX_BYTES;
        if oversized && bytes.last() != Some(&b'\n') {
            skip_line(&mut reader, &check)?;
        }
        let line = String::from_utf8_lossy(&bytes);
        let line = line.strip_suffix('\n').unwrap_or(&line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !oversized && pattern.as_ref().is_some_and(|regex| !regex.is_match(line)) {
            continue;
        }
        let mut row = format!("{offset}: ");
        if oversized || row.len() + line.len() > MAX_BYTES {
            row.extend(line.chars().take(2_000));
            row.push_str(" … [oversized line excerpt, filter may be incomplete]");
        } else {
            row.push_str(line);
        }
        if !output.is_empty() && output.len() + row.len() + 1 > MAX_BYTES {
            continuation(&mut output, offset);
            break;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&row);
        matched += 1;
    }
    if output.is_empty() {
        if pattern.is_some() {
            return Ok("[No lines matched in this range.]".into());
        }
        if offset == 0 {
            return Ok("[Empty file.]".into());
        }
        return Ok(format!("[End of file after {offset} lines.]"));
    }
    Ok(output)
}

fn skip_line(reader: &mut impl BufRead, check: &impl Fn() -> io::Result<()>) -> io::Result<u64> {
    let mut count = 0u64;
    loop {
        check()?;
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let newline = chunk.iter().position(|&b| b == b'\n');
        let used = newline.map_or(chunk.len(), |index| index + 1);
        reader.consume(used);
        count += used as u64;
        if newline.is_some() {
            break;
        }
    }
    Ok(count)
}

pub(super) fn image(file: File) -> io::Result<Value> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ImageFormat, ImageReader};
    if !file.metadata()?.is_file() {
        return Err(error("Expected a regular image file"));
    }
    let mut bytes = Vec::new();
    file.take(10_000_001).read_to_end(&mut bytes)?;
    if bytes.len() > 10_000_000 {
        return Err(error(
            "Image exceeds 10 MB. Crop or downscale it to the relevant region.",
        ));
    }
    // Sniff the data instead of trusting an extension supplied by the model.
    let reader = ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()?;
    let mime = match reader.format() {
        Some(ImageFormat::Png) => "image/png",
        Some(ImageFormat::Jpeg) => "image/jpeg",
        Some(ImageFormat::Gif) => "image/gif",
        Some(ImageFormat::WebP) => "image/webp",
        _ => return Err(error("Expected PNG, JPEG, GIF or WebP image data")),
    };
    let (width, height) = reader.into_dimensions().map_err(io::Error::other)?;
    if width == 0 || height == 0 {
        return Err(error("Image dimensions are empty"));
    }
    Ok(json!({"mime_type":mime,"data":STANDARD.encode(bytes),"width":width,"height":height}))
}
