use super::{PickKind, Picker};
use serde_json::Value;
use std::{sync::mpsc, time::Duration};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const DIRECTORY: &str = "https://www.lofigirl.com/";
const CHANNEL: &str = "https://www.youtube.com/@LofiGirl/streams";
pub(super) type Streams = Vec<(String, String)>;

pub(super) fn picker() -> Picker {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok(streams) = fetch() {
            let _ = sender.send(streams);
        }
    });
    Picker {
        kind: PickKind::Radio(Some(receiver)),
        title: "Leading radio".into(),
        results: vec![],
        selected: 0,
        filter: String::new(),
    }
}

pub(super) fn poll(picker: &mut Picker) -> bool {
    let PickKind::Radio(Some(receiver)) = &picker.kind else {
        return false;
    };
    let title = match receiver.try_recv() {
        Err(mpsc::TryRecvError::Empty) => return false,
        Err(_) => "Couldn’t load Lofi Girl streams",
        Ok(rows) if rows.is_empty() => "No live Lofi Girl streams found",
        Ok(rows) => {
            picker.results = rows;
            "Lofi Girl · Live now"
        }
    };
    picker.kind = PickKind::Radio(None);
    picker.title = title.into();
    if picker.results.is_empty() {
        picker.filter.clear();
        picker
            .results
            .push(("Browse streams on YouTube".into(), CHANNEL.into()));
    }
    true
}

fn fetch() -> Result<Streams, ()> {
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .new_agent();
    let download = |url: &str| {
        agent
            .get(url)
            .header(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
            )
            .call()
            .map_err(|_| ())?
            .body_mut()
            .with_config()
            .limit(8_000_000)
            .read_to_string()
            .map_err(|_| ())
    };
    if let Ok(html) = download(DIRECTORY) {
        let streams = directory_streams(&html);
        if !streams.is_empty() {
            return Ok(streams);
        }
    }
    parse(&download(CHANNEL)?)
}

// The official site embeds its livestream directory as JavaScript data.
// Read only the display text and YouTube IDs, never arbitrary platform URLs.
fn directory_streams(html: &str) -> Streams {
    let Some((_, listing)) = html.split_once("/listLivestreams/") else {
        return vec![];
    };
    let entry = regex::Regex::new(
        r#"[{]title:("(?:[^"\\]|\\.)*"),description:("(?:[^"\\]|\\.)*")[^{}]*platforms:\[([^\]]*)\]"#,
    )
    .unwrap();
    let youtube = regex::Regex::new(
        r#"url:"https://(?:www\.)?youtube\.com/watch\?v=([a-zA-Z0-9_-]{11})(?:[&"])"#,
    )
    .unwrap();
    let mut rows = Streams::new();
    for fields in entry.captures_iter(listing.split("</script>").next().unwrap_or_default()) {
        let Some(video) = youtube.captures(&fields[3]) else {
            continue;
        };
        let url = format!("https://www.youtube.com/watch?v={}", &video[1]);
        let (Ok(title), Ok(description)) = (
            serde_json::from_str::<String>(&fields[1]),
            serde_json::from_str::<String>(&fields[2]),
        ) else {
            continue;
        };
        let mut label = format!("{title} · {description}");
        label.retain(|c| !c.is_control());
        if !rows.iter().any(|(_, link)| link == &url) {
            rows.push((label, url));
        }
    }
    rows
}

fn parse(html: &str) -> Result<Streams, ()> {
    let (_, json) = html.split_once("var ytInitialData =").ok_or(())?;
    let data = serde_json::Deserializer::from_str(json)
        .into_iter::<Value>()
        .next()
        .ok_or(())?
        .map_err(|_| ())?;
    let tabs = data
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array)
        .ok_or(())?;
    let items = tabs
        .iter()
        .map(|tab| &tab["tabRenderer"])
        .find(|tab| tab["selected"] == true)
        .and_then(|tab| tab.pointer("/content/richGridRenderer/contents"))
        .and_then(Value::as_array)
        .ok_or(())?;
    let mut rows = Streams::new();
    for item in items {
        let video = &item["richItemRenderer"]["content"]["videoRenderer"];
        let live = video["badges"].as_array().is_some_and(|badges| {
            badges
                .iter()
                .any(|b| b["metadataBadgeRenderer"]["style"] == "BADGE_STYLE_TYPE_LIVE_NOW")
        }) || video["thumbnailOverlays"]
            .as_array()
            .is_some_and(|overlays| {
                overlays
                    .iter()
                    .any(|o| o["thumbnailOverlayTimeStatusRenderer"]["style"] == "LIVE")
            });
        if !live {
            continue;
        }
        let Some(id) = video["videoId"].as_str() else {
            continue;
        };
        if id.len() != 11
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            continue;
        }
        let url = format!("https://www.youtube.com/watch?v={id}");
        let mut title = video["title"]["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|run| run["text"].as_str())
            .collect::<String>();
        title.retain(|c| !c.is_control());
        if !title.is_empty() && !rows.iter().any(|(_, link)| link == &url) {
            rows.push((title, url));
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn radio_directory_matches_platforms_to_titles() {
        let rows = directory_streams(
            r#""abc/listLivestreams/":{v:[{title:"Skip",description:"other",platforms:[]},{title:"Study",description:"relax",image:"img",platforms:[{url:"https://example.com"},{url:"https://www.youtube.com/watch?v=abcdefghijk",title:"Youtube"}]}]}"#,
        );
        assert_eq!(
            rows,
            vec![(
                "Study · relax".into(),
                "https://www.youtube.com/watch?v=abcdefghijk".into()
            )]
        );
    }

    #[test]
    #[ignore = "requires live network access"]
    fn radio_live_directory() {
        let rows = fetch().unwrap();
        println!("{} streams: {:?}", rows.len(), rows.first());
        assert!(!rows.is_empty());
    }

    #[test]
    fn radio_lists_only_distinct_live_broadcasts() {
        let video = |id: &str, title: &str, style: &str| {
            json!({
                "richItemRenderer":{"content":{"videoRenderer":{
                    "videoId":id, "title":{"runs":[{"text":title}]},
                    "badges":[{"metadataBadgeRenderer":{"style":style}}],
                    "thumbnailOverlays":[{"thumbnailOverlayTimeStatusRenderer":{"style":style}}]
                }}}
            })
        };
        let items = [
            video("abcdefghijk", "Study", "LIVE"),
            video("abcdefghijk", "Duplicate", "LIVE"),
            video("123456789_-", "Relax", "BADGE_STYLE_TYPE_LIVE_NOW"),
            video("abcdefghijl", "Replay", "DEFAULT"),
            video("abcdefghijm", "Soon", "UPCOMING"),
            video("abc&defghij", "Invalid", "LIVE"),
        ];
        let data = json!({"contents":{"twoColumnBrowseResultsRenderer":{"tabs":[
            {"tabRenderer":{"selected":true,"content":{"richGridRenderer":{"contents":items}}}}
        ]}}});
        let rows = parse(&format!("<script>var ytInitialData = {data};</script>")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "Study");
        assert_eq!(rows[1].1, "https://www.youtube.com/watch?v=123456789_-");
        assert!(parse("Consent required").is_err());
    }

    #[test]
    fn radio_failure_offers_channel_once() {
        let (sender, receiver) = mpsc::channel();
        let mut picker = Picker {
            kind: PickKind::Radio(Some(receiver)),
            title: String::new(),
            results: vec![],
            selected: 0,
            filter: "study".into(),
        };
        assert!(!poll(&mut picker));
        drop(sender);
        assert!(poll(&mut picker));
        assert_eq!(picker.visible().next().unwrap().1, CHANNEL);
        assert!(!poll(&mut picker));
    }
}
