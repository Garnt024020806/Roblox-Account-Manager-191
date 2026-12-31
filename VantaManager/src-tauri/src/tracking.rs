// Account instance screenshots, optionally cropped to a per-account outlined
// region, and whole-desktop shots, delivered to a Discord webhook. No files
// touch disk; the resident helper's "capture"/"screencap" requests return the
// image as base64 on the same pipe it serves everything else (see
// RobloxNative.cs), so this module just decodes/re-encodes bytes in memory.
use crate::state::AppState;
use serde_json::{json, Value};
use tauri::AppHandle;

/// One attachment for a webhook message, with the shape it must be named and
/// typed as. Desktop shots are JPEG because a 4K PNG passes Discord's
/// attachment limit, and an oversized file is rejected rather than shrunk.
pub struct Shot {
    pub bytes: Vec<u8>,
    pub ext: &'static str,
    pub mime: &'static str,
}

impl Shot {
    fn png(bytes: Vec<u8>) -> Shot {
        Shot {
            bytes,
            ext: "png",
            mime: "image/png",
        }
    }
    fn jpg(bytes: Vec<u8>) -> Shot {
        Shot {
            bytes,
            ext: "jpg",
            mime: "image/jpeg",
        }
    }
}

/// Physical-pixel rectangle, as the helper reports and accepts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Monitor {
    pub rect: Rect,
    pub primary: bool,
}

/// What "the whole screen" means for one send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenScope {
    /// Every monitor in one image. Unevenly stacked screens leave black bands.
    Together,
    /// One attachment per monitor, each at its own exact size.
    Separately,
    /// The monitor Windows calls primary, or the left-most one if none claims it.
    Primary,
}

pub fn scope_from_str(raw: &str) -> ScreenScope {
    match raw.trim().to_ascii_lowercase().as_str() {
        "each" | "separate" | "per" => ScreenScope::Separately,
        "primary" => ScreenScope::Primary,
        _ => ScreenScope::Together,
    }
}

/// "x,y,w,h,primary;x,y,w,h,primary" -> monitors. A malformed group is dropped
/// rather than failing the whole reply: one bad row shouldn't hide the screens
/// that did report.
pub fn parse_monitors(text: &str) -> Vec<Monitor> {
    text.split(';')
        .filter_map(|group| {
            let n: Vec<i32> = group
                .split(',')
                .filter_map(|part| part.trim().parse::<i32>().ok())
                .collect();
            if n.len() < 5 {
                return None;
            }
            Some(Monitor {
                rect: Rect {
                    x: n[0],
                    y: n[1],
                    w: n[2],
                    h: n[3],
                },
                primary: n[4] != 0,
            })
        })
        .collect()
}

/// "x,y,w,h" for the whole virtual desktop.
pub fn parse_bounds(text: &str) -> Option<Rect> {
    let n: Vec<i32> = text
        .split(',')
        .filter_map(|part| part.trim().parse::<i32>().ok())
        .collect();
    if n.len() < 4 || n[2] <= 0 || n[3] <= 0 {
        return None;
    }
    Some(Rect {
        x: n[0],
        y: n[1],
        w: n[2],
        h: n[3],
    })
}

/// The areas to capture for one send, with the label each is reported under.
/// Falls back to the virtual-desktop bounds when no monitor reported usable
/// size, so a strange driver answer still produces a picture instead of nothing.
pub fn screen_rects(scope: ScreenScope, monitors: &[Monitor], bounds: Rect) -> Vec<(Rect, String)> {
    let usable: Vec<&Monitor> = monitors.iter().filter(|m| m.rect.w > 0 && m.rect.h > 0).collect();
    match scope {
        ScreenScope::Together => vec![(bounds, "All screens".to_string())],
        ScreenScope::Separately => usable
            .iter()
            .enumerate()
            .map(|(i, m)| (m.rect, format!("Screen {}", i + 1)))
            .collect(),
        ScreenScope::Primary => {
            let one = usable
                .iter()
                .find(|m| m.primary)
                .or_else(|| usable.first())
                .map(|m| m.rect);
            vec![(one.unwrap_or(bounds), "Primary screen".to_string())]
        }
    }
}

/// The text line above the attachments. Names the machine because one webhook
/// is often fed by more than one PC, and a bare timestamp can't tell them apart.
pub fn screen_content(scope: ScreenScope, shots: usize, when: chrono::DateTime<chrono::Utc>) -> String {
    let head: String = match scope {
        ScreenScope::Together => "All screens".to_string(),
        ScreenScope::Separately => if shots > 1 {
            format!("Screen {} displays", shots)
        } else {
            "Screen".to_string()
        },
        ScreenScope::Primary => "Primary screen".to_string(),
    };
    match std::env::var("COMPUTERNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.chars().all(|c| !c.is_control()))
    {
        Some(host) => format!("**{}** \u{2014} {} \u{2014} {}", head, host, when.format("%Y-%m-%d %H:%M:%S UTC")),
        None => format!("**{}** \u{2014} {}", head, when.format("%Y-%m-%d %H:%M:%S UTC")),
    }
}

async fn helper_image(
    app: &AppHandle,
    state: &AppState,
    cmd: &str,
    as_jpg: bool,
) -> Result<Shot, String> {
    let b64 = crate::helper::call(app, state, cmd, crate::helper::CAPTURE_TIMEOUT).await?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|_| "The screenshot came back unreadable".to_string())?;
    Ok(if as_jpg {
        Shot::jpg(bytes)
    } else {
        Shot::png(bytes)
    })
}

/// The desktop as the display shows it, retaken at lower quality until the
/// image is small enough for the message it is going into. The helper clamps the
/// rect to the virtual screen itself, so a monitor unplugged between the
/// "monitors" reply and this call costs a black edge instead of a failed send.
///
/// Each rung is a fresh grab, so a frame that moved between attempts is expected
/// rather than a bug - the alternative is refusing a send the user asked for.
pub async fn capture_screen(
    app: &AppHandle,
    state: &AppState,
    rect: Rect,
    max_bytes: usize,
) -> Result<Shot, String> {
    let mut oversize = 0usize;
    let mut from_quality = 0u32;
    for &quality in &QUALITY_LADDER {
        let shot = helper_image(
            app,
            state,
            &format!(
                "screencap|{}|{}|{}|{}|jpg|{}",
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                quality
            ),
            true,
        )
        .await?;
        if shot.bytes.len() <= max_bytes {
            if oversize > 0 {
                crate::native::emit_log(
                    app,
                    "info",
                    "webhook",
                    &format!(
                        "Screen was {} MB at quality {}, re-shot at {} and came back {} MB.",
                        mb(oversize),
                        from_quality,
                        quality,
                        mb(shot.bytes.len())
                    ),
                    None,
                );
            }
            return Ok(shot);
        }
        oversize = shot.bytes.len();
        from_quality = quality;
    }
    Err(format!(
        "The screen is still {} MB at the lowest quality, past the {} MB this app will put in one message, so nothing was sent. Pick fewer screens, or send the windows instead.",
        mb(oversize),
        mb(WEBHOOK_BUDGET_BYTES)
    ))
}

/// Discord's non-Nitro ceiling for a webhook's attachments. It refuses an
/// oversized message instead of shrinking it, so the capture aims under it and
/// leaves room for the multipart framing and the text line above the images.
const WEBHOOK_BUDGET_BYTES: usize = 8 * 1024 * 1024;

/// Quality steps for a JPEG re-shoot, walked top-down until the image fits.
/// Shared by the desktop and the window path: the ladder describes what the
/// encoder can do, not what was captured, so the two cannot drift apart.
const QUALITY_LADDER: [u32; 5] = [85, 70, 55, 40, 25];

/// What one image may cost when the message carries `count` of them, so a
/// four-monitor send shares the budget rather than each claiming all of it.
pub fn budget_per_image(count: usize) -> usize {
    WEBHOOK_BUDGET_BYTES / count.max(1)
}

fn mb(bytes: usize) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

pub async fn monitors(app: &AppHandle, state: &AppState) -> Result<Vec<Monitor>, String> {
    let text = crate::helper::call(app, state, "monitors", crate::helper::DEFAULT_TIMEOUT).await?;
    let list = parse_monitors(text.trim());
    if list.is_empty() {
        return Err("The displays on this PC could not be read".to_string());
    }
    Ok(list)
}

/// The monitors, plus the desktop box they sit in. The helper's own
/// virtual-desktop answer is preferred; the union is the fallback for a driver
/// that answers with nothing usable.
async fn desktop_geometry(app: &AppHandle, state: &AppState) -> Result<(Vec<Monitor>, Rect), String> {
    let list = monitors(app, state).await?;
    let bounds = crate::helper::call(app, state, "screenbounds", crate::helper::DEFAULT_TIMEOUT)
        .await
        .ok()
        .and_then(|t| parse_bounds(t.trim()))
        .unwrap_or_else(|| union_of(&list));
    Ok((list, bounds))
}

/// Everything the UI needs to describe the screen modes before sending: how many
/// displays there are, and the real pixel sizes each mode will capture.
pub async fn screen_info(app: &AppHandle, state: &AppState) -> Result<Value, String> {
    let (list, bounds) = desktop_geometry(app, state).await?;
    let rects: Vec<Value> = list
        .iter()
        .map(|m| {
            json!({
                "x": m.rect.x, "y": m.rect.y, "w": m.rect.w, "h": m.rect.h,
                "primary": m.primary,
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "count": list.len(),
        "monitors": rects,
        "bounds": { "x": bounds.x, "y": bounds.y, "w": bounds.w, "h": bounds.h },
    }))
}

/// The smallest rect holding every monitor; what "all screens" means if the
/// helper's own virtual-desktop answer is unusable.
fn union_of(monitors: &[Monitor]) -> Rect {
    let mut rects: Vec<&Monitor> = monitors.iter().filter(|m| m.rect.w > 0 && m.rect.h > 0).collect();
    if rects.is_empty() {
        return Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };
    }
    rects.sort_by_key(|m| m.rect.x);
    let left = rects.first().unwrap().rect.x;
    let right = rects.iter().map(|m| m.rect.x + m.rect.w).max().unwrap_or(left);
    rects.sort_by_key(|m| m.rect.y);
    let top = rects.first().unwrap().rect.y;
    let bottom = rects.iter().map(|m| m.rect.y + m.rect.h).max().unwrap_or(top);
    Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    }
}

/// One webhook message holding the desktop, whatever scope was asked for.
/// Returns how many images actually went out, so the UI can say "2 screens"
/// instead of claiming a send it didn't see.
pub async fn send_screen(
    app: &AppHandle,
    state: &AppState,
    webhook_url: &str,
    scope: ScreenScope,
) -> Result<usize, String> {
    validate_webhook_url(webhook_url)?;
    let (list, bounds) = desktop_geometry(app, state).await?;
    if bounds.w <= 0 || bounds.h <= 0 {
        return Err("This PC reported a screen of no size, so there is nothing to capture.".to_string());
    }
    let targets = screen_rects(scope, &list, bounds);
    if targets.is_empty() {
        return Err("No monitor reported a usable size.".to_string());
    }
    let mut shots = Vec::new();
    let mut last_error = String::new();
    let cap = budget_per_image(targets.len());
    for (rect, _) in targets {
        match capture_screen(app, state, rect, cap).await {
            Ok(shot) => shots.push(shot),
            // One failed monitor doesn't cancel the others; the message says how
            // many screens it carried.
            Err(e) => last_error = e,
        }
    }
    if shots.is_empty() {
        return Err(if last_error.is_empty() {
            "The screenshot failed".to_string()
        } else {
            last_error
        });
    }
    let sent = shots.len();
    let content = screen_content(scope, sent, chrono::Utc::now());
    send_to_discord_webhook(state, webhook_url, shots, &content).await?;
    Ok(sent)
}

/// How many images a window send will carry: one per outlined spot, or the whole
/// window when the account has none. The budget is split over this, not over the
/// account count, because three spots on one account is still three attachments.
fn planned_images(shots: &[(String, String, Vec<(f64, f64, f64, f64)>)]) -> usize {
    shots.iter().map(|(_, _, regions)| regions.len().max(1)).sum()
}

/// One webhook message holding several Roblox windows, each with its own
/// outlined spots. A window that isn't running is reported, not fatal: the
/// point of the bulk action is that the rest still arrive.
pub async fn send_windows(
    app: &AppHandle,
    state: &AppState,
    webhook_url: &str,
    shots: &[(String, String, Vec<(f64, f64, f64, f64)>)],
) -> Result<Vec<String>, String> {
    validate_webhook_url(webhook_url)?;
    let cap = budget_per_image(planned_images(shots));
    let mut images = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (id, label, regions) in shots {
        let before = images.len();
        if regions.is_empty() {
            match capture_window_shot(app, state, id, label, None, cap).await {
                Ok(shot) => images.push(shot),
                Err(_) => skipped.push(label.clone()),
            }
        } else {
            for region in regions {
                match capture_window_shot(app, state, id, label, Some(*region), cap).await {
                    Ok(shot) => images.push(shot),
                    Err(_) => break,
                }
            }
            if images.len() == before {
                skipped.push(label.clone());
            }
        }
    }
    if images.is_empty() {
        return Err(if skipped.is_empty() {
            "Nothing could be captured".to_string()
        } else {
            format!("None of the {} window(s) could be captured.", skipped.len())
        });
    }
    let content = format!(
        "**{} Roblox window{}** \u{2014} {}",
        images.len(),
        if images.len() == 1 { "" } else { "s" },
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
    );
    send_to_discord_webhook(state, webhook_url, images, &content).await?;
    Ok(skipped)
}

fn running_pid(state: &AppState, account_id: &str) -> Result<u32, String> {
    state
        .account_pids
        .lock()
        .unwrap()
        .get(account_id)
        .copied()
        .ok_or_else(|| "No running instance for this account".to_string())
}

/// The helper's `capture` line. Fractions are always sent - `0 0 1 1` is the
/// whole window, measured against the same DWM frame rect the bare form uses, and
/// the JPEG tail only exists on the fractional form of the protocol. '.' is the
/// decimal separator because the helper parses these with the invariant culture.
fn capture_command(pid: u32, region: Option<(f64, f64, f64, f64)>, jpeg: Option<u32>) -> String {
    let (x, y, w, h) = region.unwrap_or((0.0, 0.0, 1.0, 1.0));
    let mut cmd = format!("capture|{}|{}|{}|{}|{}", pid, x, y, w, h);
    if let Some(quality) = jpeg {
        cmd.push_str("|jpg|");
        cmd.push_str(&quality.to_string());
    }
    cmd
}

/// One account window, kept inside the share of the message it was given.
///
/// PNG goes first: `PrintWindow` output is outlined text over flat UI, which is
/// where PNG wins, and shrinking that to JPEG to save bytes trades the one thing
/// the pictures are for. The ladder only runs when the PNG is over budget, so the
/// common send stays exactly as it was. A window that still does not fit is
/// logged and refused rather than posted as a file Discord will drop.
pub async fn capture_window_shot(
    app: &AppHandle,
    state: &AppState,
    account_id: &str,
    label: &str,
    region: Option<(f64, f64, f64, f64)>,
    max_bytes: usize,
) -> Result<Shot, String> {
    let pid = running_pid(state, account_id)?;
    let shot = helper_image(app, state, &capture_command(pid, region, None), false).await?;
    if shot.bytes.len() <= max_bytes {
        return Ok(shot);
    }
    let mut oversize = shot.bytes.len();
    for &quality in &QUALITY_LADDER {
        let retry =
            helper_image(app, state, &capture_command(pid, region, Some(quality)), true).await?;
        if retry.bytes.len() <= max_bytes {
            crate::native::emit_log(
                app,
                "info",
                "webhook",
                &format!(
                    "{} was {} MB as PNG, re-shot at quality {} and came back {} MB.",
                    label,
                    mb(oversize),
                    quality,
                    mb(retry.bytes.len())
                ),
                None,
            );
            return Ok(retry);
        }
        oversize = retry.bytes.len();
    }
    crate::native::emit_log(
        app,
        "warn",
        "webhook",
        &format!(
            "{} is still {} MB at the lowest quality, past the {} MB one image may take in this message, so it was not sent.",
            label,
            mb(oversize),
            mb(max_bytes)
        ),
        None,
    );
    Err("The window is too big for the message even at the lowest quality".to_string())
}

pub async fn capture_account_png(
    app: &AppHandle,
    state: &AppState,
    account_id: &str,
    region: Option<(f64, f64, f64, f64)>,
) -> Result<Vec<u8>, String> {
    let pid = running_pid(state, account_id)?;
    let b64 = crate::helper::call(
        app,
        state,
        &capture_command(pid, region, None),
        crate::helper::CAPTURE_TIMEOUT,
    )
    .await?;

    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| e.to_string())
}

pub async fn capture_preview_b64(
    app: &AppHandle,
    state: &AppState,
    account_id: &str,
) -> Result<String, String> {
    let png = capture_account_png(app, state, account_id, None).await?;
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.encode(&png))
}

// Screenshots of a logged-in game session are about as sensitive as this app
// gets, and the destination is free text in the UI. Restrict it to real
// Discord webhook endpoints so a typo (or a URL pasted from somewhere else)
// can't quietly ship captures to a third party.
const DISCORD_WEBHOOK_HOSTS: [&str; 6] = [
    "discord.com",
    "www.discord.com",
    "canary.discord.com",
    "ptb.discord.com",
    "discordapp.com",
    "www.discordapp.com",
];

pub fn validate_webhook_url(url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(url.trim()).map_err(|_| {
        "That doesn't look like a URL. Paste the full Discord webhook URL.".to_string()
    })?;
    if parsed.scheme() != "https" {
        return Err("The webhook URL must start with https://".to_string());
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if !DISCORD_WEBHOOK_HOSTS.contains(&host.as_str()) {
        return Err(format!(
            "Only Discord webhooks are allowed, but this points at {}.",
            if host.is_empty() { "no host" } else { &host }
        ));
    }
    if !parsed.path().starts_with("/api/webhooks/") {
        return Err("That's a Discord URL but not a webhook - it should look like https://discord.com/api/webhooks/...".to_string());
    }
    Ok(())
}

// Discord's multi-attachment webhook format: each file gets its own part
// named files[0], files[1], etc, all in one POST; one message per capture
// pass instead of spamming a separate message per outlined spot.
pub async fn send_to_discord_webhook(
    state: &AppState,
    webhook_url: &str,
    images: Vec<Shot>,
    content: &str,
) -> Result<(), String> {
    let mut form = reqwest::multipart::Form::new().text("content", content.to_string());
    for (i, image) in images.into_iter().enumerate() {
        let part = reqwest::multipart::Part::bytes(image.bytes)
            .file_name(format!("screenshot-{}.{}", i + 1, image.ext))
            .mime_str(image.mime)
            .map_err(|e| e.to_string())?;
        form = form.part(format!("files[{}]", i), part);
    }
    let resp = state
        .http
        .post(webhook_url)
        .multipart(form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().is_success() {
        Ok(())
    } else {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Err(format!(
            "Webhook returned {}: {}",
            status,
            body.chars().take(300).collect::<String>()
        ))
    }
}

pub async fn capture_and_send(
    app: &AppHandle,
    state: &AppState,
    account_id: &str,
    username: &str,
    webhook_url: &str,
    regions: Vec<(f64, f64, f64, f64)>,
) -> Result<(), String> {
    // Checked before capturing, not just before sending: no point taking a
    // screenshot we're not allowed to deliver.
    validate_webhook_url(webhook_url)?;
    let cap = budget_per_image(if regions.is_empty() { 1 } else { regions.len() });
    let mut images = Vec::new();
    if regions.is_empty() {
        images.push(capture_window_shot(app, state, account_id, username, None, cap).await?);
    } else {
        for region in regions {
            images.push(
                capture_window_shot(app, state, account_id, username, Some(region), cap).await?,
            );
        }
    }
    let content = format!(
        "**{}** \u{2014} {}",
        username,
        chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC")
    );
    send_to_discord_webhook(state, webhook_url, images, &content).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_real_discord_webhooks() {
        for url in [
            "https://discord.com/api/webhooks/123456/abcDEF-_123",
            "https://canary.discord.com/api/webhooks/1/t",
            "https://ptb.discord.com/api/webhooks/1/t",
            "https://discordapp.com/api/webhooks/1/t",
            "  https://discord.com/api/webhooks/1/t  ",
        ] {
            assert!(validate_webhook_url(url).is_ok(), "rejected {}", url);
        }
    }

    #[test]
    fn rejects_other_hosts() {
        for url in [
            "https://example.com/api/webhooks/1/t",
            "https://discord.com.evil.test/api/webhooks/1/t",
            "https://notdiscord.com/api/webhooks/1/t",
            "https://discord.evil.com/api/webhooks/1/t",
        ] {
            assert!(validate_webhook_url(url).is_err(), "accepted {}", url);
        }
    }

    #[test]
    fn rejects_plaintext_http() {
        assert!(validate_webhook_url("http://discord.com/api/webhooks/1/t").is_err());
    }

    #[test]
    fn rejects_discord_urls_that_are_not_webhooks() {
        assert!(validate_webhook_url("https://discord.com/channels/1/2").is_err());
        assert!(validate_webhook_url("https://discord.com/").is_err());
    }

    #[test]
    fn rejects_junk() {
        for url in ["", "   ", "not a url", "discord.com/api/webhooks/1/t"] {
            assert!(validate_webhook_url(url).is_err(), "accepted {:?}", url);
        }
    }

    fn mon(x: i32, y: i32, w: i32, h: i32, primary: bool) -> Monitor {
        Monitor {
            rect: Rect { x, y, w, h },
            primary,
        }
    }

    #[test]
    fn monitor_rows_parse_and_bad_ones_drop() {
        let list = parse_monitors("1920,0,1920,1080,0;0,0,1920,1080,1;junk;3840,0,10");
        assert_eq!(
            list,
            vec![mon(1920, 0, 1920, 1080, false), mon(0, 0, 1920, 1080, true)],
            "the helper's order is kept and a short row is skipped, not fatal"
        );
        assert_eq!(parse_monitors(""), vec![]);
        assert_eq!(
            parse_bounds("0,0,3840,1080"),
            Some(Rect {
                x: 0,
                y: 0,
                w: 3840,
                h: 1080
            })
        );
        // A zero-width answer is not a screen; the caller falls back to the
        // monitor union instead of capturing nothing.
        assert_eq!(parse_bounds("0,0,0,1080"), None);
    }

    #[test]
    fn screen_scopes_pick_the_right_areas() {
        let two = vec![mon(0, 0, 1920, 1080, true), mon(1920, 0, 2560, 1440, false)];
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 4480,
            h: 1440,
        };
        let together = screen_rects(ScreenScope::Together, &two, bounds);
        assert_eq!(together.len(), 1);
        assert_eq!(together[0].0, bounds);

        let each = screen_rects(ScreenScope::Separately, &two, bounds);
        assert_eq!(
            each.iter().map(|e| e.0).collect::<Vec<_>>(),
            vec![two[0].rect, two[1].rect],
            "each monitor keeps its own size, so no black band is shipped"
        );
        assert_eq!(each[1].1, "Screen 2");

        let primary = screen_rects(ScreenScope::Primary, &two, bounds);
        assert_eq!(primary.len(), 1);
        assert_eq!(primary[0].0, Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080
        });
        // No monitor flagged primary (some drivers do this) still answers with a
        // real screen rather than an empty list.
        let unflagged = vec![mon(1920, 0, 1920, 1080, false)];
        assert_eq!(
            screen_rects(ScreenScope::Primary, &unflagged, bounds)[0].0,
            unflagged[0].rect
        );
        assert_eq!(
            screen_rects(ScreenScope::Separately, &[], bounds),
            Vec::<(Rect, String)>::new(),
            "no monitor means nothing to attach, and the caller says so"
        );
    }

    #[test]
    fn the_union_of_monitors_is_the_desktop_when_the_helper_says_nothing() {
        let two = vec![mon(0, 300, 1920, 1080, true), mon(1920, 0, 2560, 1440, false)];
        assert_eq!(
            union_of(&two),
            Rect {
                x: 0,
                y: 0,
                w: 4480,
                h: 1440
            },
            "the box spans 0..4480 wide and 0..1440 tall; the shifted monitor is inside that"
        );
        assert_eq!(
            union_of(&[]),
            Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0
            }
        );
    }

    #[test]
    fn scope_names_come_from_the_ui_values() {
        assert_eq!(scope_from_str("each"), ScreenScope::Separately);
        assert_eq!(scope_from_str("  Primary "), ScreenScope::Primary);
        assert_eq!(scope_from_str("all"), ScreenScope::Together);
        // An unknown or missing value captures the whole desktop, which is the
        // asked-for behaviour, rather than silently sending nothing.
        assert_eq!(scope_from_str(""), ScreenScope::Together);
    }

    #[test]
    fn the_screen_heading_names_the_scope_and_the_display_count() {
        let when = chrono::DateTime::parse_from_rfc3339("2026-12-31T18:20:11Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let together = screen_content(ScreenScope::Together, 1, when);
        assert!(together.contains("**All screens**"), "{}", together);
        assert!(together.contains("2026-12-31 18:20:11 UTC"), "{}", together);
        let each = screen_content(ScreenScope::Separately, 2, when);
        assert!(each.contains("2 displays"), "{}", each);
        let one = screen_content(ScreenScope::Separately, 1, when);
        assert!(!one.contains("displays"), "{}", one);
    }

    #[test]
    fn the_screen_budget_is_shared_between_the_images() {
        assert_eq!(budget_per_image(1), 8 * 1024 * 1024);
        assert_eq!(budget_per_image(2), 4 * 1024 * 1024);
        assert_eq!(
            budget_per_image(0),
            8 * 1024 * 1024,
            "an empty send keeps the whole budget instead of dividing by zero"
        );
        assert!(
            budget_per_image(4) < budget_per_image(3),
            "more screens means a tighter cap on each"
        );
    }

    #[test]
    fn the_quality_ladder_starts_where_a_normal_send_does() {
        assert_eq!(
            QUALITY_LADDER[0], 85,
            "the first rung is what a screen send used before it could retry"
        );
        for pair in QUALITY_LADDER.windows(2) {
            assert!(pair[1] < pair[0], "{:?} must step down", QUALITY_LADDER);
        }
        assert!(
            *QUALITY_LADDER.last().unwrap() >= 5,
            "the helper clamps quality at 5, so a rung below it would be a wasted grab"
        );
    }

    #[test]
    fn an_over_size_screen_names_the_sizes_in_mb() {
        assert_eq!(mb(8 * 1024 * 1024), "8.0");
        assert_eq!(mb(1024 * 1024 / 2), "0.5");
        assert_eq!(mb(0), "0.0", "nothing is rounded up into claiming a megabyte");
    }

    #[test]
    fn the_window_command_carries_fractions_and_the_jpeg_tail_only_when_asked() {
        // Whole window, no encoder asked for: still the fractional form, because
        // 0 0 1 1 is the same rect (measured byte-identical against the bare
        // "capture|pid") and the tail has nowhere else to sit.
        assert_eq!(capture_command(4321, None, None), "capture|4321|0|0|1|1");
        assert_eq!(
            capture_command(4321, None, Some(55)),
            "capture|4321|0|0|1|1|jpg|55"
        );
        assert_eq!(
            capture_command(7, Some((0.1, 0.25, 0.5, 1.0)), Some(25)),
            "capture|7|0.1|0.25|0.5|1|jpg|25",
            "the helper reads doubles with the invariant culture, so a comma here would break the parse"
        );
        assert!(
            !capture_command(7, Some((0.25, 0.0, 1.0, 1.0)), None).contains(','),
            "a locale decimal comma would be read as a field separator"
        );
    }

    #[test]
    fn the_window_budget_is_split_over_images_not_accounts() {
        let shot = |regions: usize| {
            (
                "id".to_string(),
                "account".to_string(),
                (0..regions)
                    .map(|i| (0.0, i as f64 / 4.0, 1.0, 0.25))
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(planned_images(&[]), 0);
        assert_eq!(planned_images(&[shot(0)]), 1, "no spots is one whole window");
        assert_eq!(planned_images(&[shot(3)]), 3);
        assert_eq!(
            planned_images(&[shot(0), shot(2), shot(3)]),
            6,
            "two accounts with five spots between them are six attachments, not two"
        );
        assert_eq!(
            budget_per_image(planned_images(&[shot(0), shot(3)])),
            8 * 1024 * 1024 / 4,
            "each of four images may take a quarter of the message"
        );
    }
}
