use serde_json::Value;
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const HOSTS: [&str; 2] = ["fd.api.iris.microsoft.com", "arc.msn.com"];

const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub id: String,
    pub place: String,
    pub title: String,
    pub story: String,
    pub credit: String,
    pub image_url: String,
    pub portrait_url: String,
}

pub fn agent() -> Agent {
    Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(90)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .user_agent("Mozilla/5.0")
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

/// Asks for four random photos. English text works for every country.
pub fn request(agent: &Agent, country: &str) -> Result<Vec<Found>, String> {
    let mut last = String::new();
    for host in HOSTS {
        let url = format!(
            "https://{host}/v4/api/selection?placement=88000820&bcnt=4&country={country}&locale=en-US&fmt=json"
        );
        let body = agent
            .get(&url)
            .call()
            .and_then(|mut r| r.body_mut().read_to_string());
        match body.map_err(|e| e.to_string()).and_then(|b| parse(&b)) {
            Ok(photos) => return Ok(photos),
            Err(e) => last = format!("{host}: {e}"),
        }
    }
    Err(last)
}

/// The API gives no dates. The upload date from the image server is the closest thing to one.
/// Microsoft uploads the photos in batches of about 40, so many share a day.
pub fn upload_date<B>(response: &ureq::http::Response<B>) -> Option<String> {
    sortable_date(response.headers().get("last-modified")?.to_str().ok()?)
}

/// Turns `Tue, 10 Mar 2026 06:30:51 GMT` into `2026-03-10 06:30:51`, which sorts as text.
fn sortable_date(http_date: &str) -> Option<String> {
    let parts: Vec<&str> = http_date.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts[..] else { return None };
    let month = MONTHS.iter().position(|m| m[..3] == *month)? + 1;
    let (day, year): (u32, u32) = (day.parse().ok()?, year.parse().ok()?);
    Some(format!("{year:04}-{month:02}-{day:02} {time}"))
}

/// Turns `2026-03-10 06:30:51` into `10 March 2026`.
pub fn readable_date(uploaded: &str) -> Option<String> {
    let mut parts = uploaded.split_once(' ')?.0.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    let month = MONTHS.get(month.parse::<usize>().ok()?.checked_sub(1)?)?;
    Some(format!("{} {month} {year}", day.trim_start_matches('0')))
}

pub fn parse(body: &str) -> Result<Vec<Found>, String> {
    let json: Value = serde_json::from_str(body).map_err(|e| format!("unreadable response: {e}"))?;
    let items = json["batchrsp"]["items"]
        .as_array()
        .ok_or("the response contained no photos")?;
    Ok(items
        .iter()
        // Each item is JSON stored as a string inside the outer JSON.
        .filter_map(|i| serde_json::from_str::<Value>(i["item"].as_str()?).ok())
        .filter_map(|v| read_ad(&v["ad"]))
        .collect())
}

fn read_ad(ad: &Value) -> Option<Found> {
    let text = |key: &str| ad[key].as_str().unwrap_or("").trim().to_string();
    let image_url = asset(ad, "landscapeImage")?;
    let id = query_value(&text("ctaUri"), "spotlightid").unwrap_or_else(|| name_without_guid(&image_url));
    let title = text("title");
    let place = text("iconHoverText")
        .lines()
        .next()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map_or_else(|| title.clone(), str::to_string);
    Some(Found {
        id,
        place,
        title,
        story: text("description"),
        credit: text("copyright"),
        portrait_url: asset(ad, "portraitImage").unwrap_or_default(),
        image_url,
    })
}

/// Microsoft fills unused image slots with a file called `empty.jpg`.
fn asset(ad: &Value, key: &str) -> Option<String> {
    let url = ad[key]["asset"].as_str()?;
    (url.starts_with("https://") && !url.ends_with("empty.jpg")).then(|| url.to_string())
}

fn query_value(uri: &str, key: &str) -> Option<String> {
    let query = uri.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k.eq_ignore_ascii_case(key) && !v.is_empty()).then(|| v.to_string())
    })
}

fn name_without_guid(url: &str) -> String {
    let name = url.rsplit('/').next().unwrap_or(url);
    let name = name.split_once('_').map_or(name, |(_, rest)| rest);
    name.trim_end_matches(".jpg").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(ad: Value) -> String {
        let item = serde_json::json!({ "ad": ad }).to_string();
        serde_json::json!({ "batchrsp": { "items": [{ "item": item }] } }).to_string()
    }

    #[test]
    fn reads_a_full_response() {
        let photos = parse(include_str!("../tests/response.json")).unwrap();
        assert_eq!(photos.len(), 4);
        for p in photos {
            assert!(!p.id.is_empty() && !p.id.contains('&'), "{p:?}");
            assert!(p.image_url.ends_with("_3840x2160.jpg"), "{p:?}");
            assert!(!p.place.is_empty() && !p.place.contains('\n'), "{p:?}");
            assert!(!p.story.is_empty() && !p.credit.is_empty(), "{p:?}");
        }
    }

    #[test]
    fn skips_empty_placeholder_images() {
        let body = wrap(serde_json::json!({
            "landscapeImage": { "asset": "https://x.test/abc_empty.jpg" }, "title": "t"
        }));
        assert!(parse(&body).unwrap().is_empty());
    }

    #[test]
    fn falls_back_to_the_file_name_and_title() {
        let body = wrap(serde_json::json!({
            "landscapeImage": { "asset": "https://x.test/1b2c-3d_ds_fjord_3840x2160.jpg" }, "title": "Fjord"
        }));
        let p = &parse(&body).unwrap()[0];
        assert_eq!(p.id, "ds_fjord_3840x2160");
        assert_eq!(p.place, "Fjord");
    }

    #[test]
    fn reads_upload_dates() {
        let date = sortable_date("Tue, 10 Mar 2026 06:30:51 GMT").unwrap();
        assert_eq!(date, "2026-03-10 06:30:51");
        assert_eq!(readable_date(&date).unwrap(), "10 March 2026");
        assert_eq!(readable_date("2025-12-09 00:00:00").unwrap(), "9 December 2025");
        for bad in ["", "yesterday", "Tue, 10 Foo 2026 06:30:51 GMT"] {
            assert!(sortable_date(bad).is_none() && readable_date(bad).is_none());
        }
    }

    #[test]
    fn rejects_error_pages() {
        assert!(parse("<html>500</html>").is_err());
        assert!(parse(r#"{"batchrsp":{"errors":[{"code":2040}]}}"#).is_err());
    }
}
