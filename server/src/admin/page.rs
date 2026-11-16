//! HTML for the admin dashboard. No scripts, no inline styles, no external resources
//! (the CSP forbids them); every value is escaped.

use std::fmt::Write as _;

use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use synk_proto::api::AccountStatus;
use synk_proto::identity::DeviceKey;

use crate::crypto;
use crate::db::admin::{AccountRow, Counts};

/// An HTML response.
pub(super) fn html(status: StatusCode, body: String) -> Response {
    (
        status,
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

/// A page with one message.
pub(super) fn error(status: StatusCode, message: &str) -> Response {
    let body = format!(
        "{}<main>\n<p class=\"notice\" role=\"alert\">{}</p>\n\
         <p><a href=\"/admin\">Back</a></p>\n</main>\n",
        header(None),
        esc(message)
    );
    html(status, shell(&body))
}

fn shell(body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"referrer\" content=\"no-referrer\">\n\
         <meta name=\"color-scheme\" content=\"light\">\n\
         <title>Synk admin</title>\n<link rel=\"stylesheet\" href=\"/admin/admin.css\">\n\
         <link rel=\"icon\" href=\"/admin/favicon.svg\" type=\"image/svg+xml\">\n\
         </head>\n<body>\n<div class=\"wrap\">\n{body}</div>\n</body>\n</html>\n"
    )
}

/// The brand row. `end` is the right-hand side (domain and log-out form), if any.
fn header(end: Option<&str>) -> String {
    format!(
        "<header>\n<p class=\"brand\"><img src=\"/admin/favicon.svg\" width=\"24\" height=\"24\" \
         alt=\"\">Synk admin</p>\n{}</header>\n",
        end.unwrap_or("")
    )
}

/// Decorative arcs, a dotted path and nodes for the dashboard's top-right corner.
const DECO_SMALL: &str = "<svg class=\"deco-small\" viewBox=\"0 0 290 190\" fill=\"none\" \
     stroke=\"#0A839F\" aria-hidden=\"true\" focusable=\"false\">\
     <g stroke-opacity=\"0.16\" stroke-width=\"1.2\">\
     <circle cx=\"250\" cy=\"-10\" r=\"60\"/><circle cx=\"250\" cy=\"-10\" r=\"120\"/>\
     <circle cx=\"250\" cy=\"-10\" r=\"180\"/><circle cx=\"250\" cy=\"-10\" r=\"240\"/></g>\
     <g stroke-opacity=\"0.3\" stroke-width=\"1.2\" stroke-linecap=\"round\" stroke-dasharray=\"0.5 5\">\
     <path d=\"M10 120 L210 50\"/><path d=\"M70 150 L250 90\"/></g>\
     <g stroke-opacity=\"0.4\" stroke-width=\"1.4\" fill=\"#F8F8F5\">\
     <circle cx=\"10\" cy=\"120\" r=\"4\"/><circle cx=\"70\" cy=\"150\" r=\"4\"/>\
     <circle cx=\"210\" cy=\"50\" r=\"4\"/><circle cx=\"250\" cy=\"90\" r=\"4\"/></g></svg>\n";

/// Arcs, nodes, a laptop and a phone for the sign-in page's bottom-right corner.
const DECO_LARGE: &str = "<svg class=\"deco-large\" viewBox=\"650 220 630 580\" fill=\"none\" \
     stroke=\"#0A839F\" aria-hidden=\"true\" focusable=\"false\">\
     <g stroke-opacity=\"0.16\" stroke-width=\"1.4\">\
     <circle cx=\"1220\" cy=\"760\" r=\"110\"/><circle cx=\"1220\" cy=\"760\" r=\"200\"/>\
     <circle cx=\"1220\" cy=\"760\" r=\"300\"/><circle cx=\"1220\" cy=\"760\" r=\"410\"/>\
     <circle cx=\"1220\" cy=\"760\" r=\"530\"/></g>\
     <g stroke=\"#94A3B8\" stroke-opacity=\"0.35\" stroke-width=\"1.4\">\
     <rect x=\"960\" y=\"480\" width=\"230\" height=\"150\" rx=\"10\"/>\
     <path d=\"M940 630 H1210\"/><rect x=\"770\" y=\"620\" width=\"64\" height=\"120\" rx=\"10\"/>\
     <path d=\"M670 430 L810 510 L880 400 L1040 380 M810 510 L770 620\"/></g>\
     <path d=\"M834 680 C880 670 880 610 955 550\" stroke-opacity=\"0.4\" stroke-width=\"1.6\" \
     stroke-linecap=\"round\" stroke-dasharray=\"0.5 6\"/>\
     <g stroke-opacity=\"0.45\" stroke-width=\"1.6\" fill=\"#F8F8F5\">\
     <circle cx=\"670\" cy=\"430\" r=\"4\"/><circle cx=\"880\" cy=\"400\" r=\"4\"/>\
     <circle cx=\"1040\" cy=\"380\" r=\"4\"/><circle cx=\"810\" cy=\"510\" r=\"6\"/></g></svg>\n";

/// The login form. `csrf` is the double-submit token also set as a cookie.
pub(super) fn login(csrf: &str, message: Option<&str>) -> String {
    let mut b = header(None);
    b.push_str("<main class=\"signin\">\n<h1>Sign in</h1>\n");
    if let Some(m) = message {
        let _ = writeln!(b, "<p class=\"notice\" role=\"alert\">{}</p>", esc(m));
    }
    let _ = write!(
        b,
        "<form class=\"login\" method=\"post\" action=\"/admin/login\">\n\
         <input type=\"hidden\" name=\"csrf\" value=\"{}\">\n\
         <input class=\"sr\" id=\"username\" name=\"username\" value=\"{}\" readonly \
         autocomplete=\"username\" aria-label=\"Username\" tabindex=\"-1\">\n\
         <label for=\"password\">Password</label>\n\
         <input id=\"password\" name=\"password\" type=\"password\" required autofocus \
         autocomplete=\"current-password\">\n\
         <button type=\"submit\" class=\"primary\">Sign in</button>\n</form>\n\
         <p class=\"muted\">Only the server owner can sign in.</p>\n</main>\n",
        esc(csrf),
        super::ADMIN_USERNAME,
    );
    b.push_str(DECO_LARGE);
    shell(&b)
}

/// A dashboard tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    /// Accounts waiting for approval (the default).
    Waiting,
    /// Approved accounts.
    Approved,
    /// Disabled accounts.
    Disabled,
}

impl Tab {
    /// The tab named by the `tab` query value; anything unknown is [`Tab::Waiting`].
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("approved") => Self::Approved,
            Some("disabled") => Self::Disabled,
            _ => Self::Waiting,
        }
    }

    /// The `tab` query value.
    fn key(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Approved => "approved",
            Self::Disabled => "disabled",
        }
    }

    /// The account status listed under this tab.
    pub(super) fn status(self) -> AccountStatus {
        match self {
            Self::Waiting => AccountStatus::Pending,
            Self::Approved => AccountStatus::Approved,
            Self::Disabled => AccountStatus::Disabled,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::Approved => "Approved",
            Self::Disabled => "Disabled",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            Self::Waiting => "No one is waiting. New accounts appear here.",
            Self::Approved => "No approved accounts yet.",
            Self::Disabled => "No disabled accounts.",
        }
    }
}

/// The dashboard: `rows` are the accounts of `tab`; `domain` is the public domain, if
/// configured; `now` is Unix seconds (for "2 h ago").
pub(super) fn dashboard(
    csrf: &str,
    counts: &Counts,
    tab: Tab,
    rows: &[AccountRow],
    domain: Option<&str>,
    now: i64,
) -> String {
    let csrf = esc(csrf);
    let mut end = String::new();
    if let Some(d) = domain {
        let _ = writeln!(end, "<span class=\"domain\">{}</span>", esc(d));
    }
    let _ = writeln!(
        end,
        "<form method=\"post\" action=\"/admin/logout\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button type=\"submit\" class=\"link\">Log out</button></form>"
    );
    let mut b = header(Some(&format!("<div class=\"hend\">{end}</div>\n")));
    b.push_str(DECO_SMALL);
    let mut stats = format!(
        "{} waiting · {} approved · {} disabled",
        counts.pending, counts.approved, counts.disabled
    );
    if counts.rejected > 0 {
        let _ = write!(stats, " · {} rejected", counts.rejected);
    }
    let _ = write!(
        stats,
        " · {} {} · {} held",
        counts.active_holds,
        if counts.active_holds == 1 {
            "hold"
        } else {
            "holds"
        },
        bytes(counts.held_bytes)
    );
    let _ = write!(
        b,
        "<main>\n<h1>Accounts</h1>\n<p class=\"stats\">{stats}</p>\n\
         <nav class=\"tabs\" aria-label=\"Accounts\">\n"
    );
    for (t, n) in [
        (Tab::Waiting, counts.pending),
        (Tab::Approved, counts.approved),
        (Tab::Disabled, counts.disabled),
    ] {
        let current = if t == tab {
            " aria-current=\"page\""
        } else {
            ""
        };
        let _ = writeln!(
            b,
            "<a href=\"/admin?tab={}\"{current}>{}<span class=\"n\">{n}</span></a>",
            t.key(),
            t.label()
        );
    }
    b.push_str("</nav>\n");

    if rows.is_empty() {
        let _ = writeln!(b, "<p class=\"empty\">{}</p>", tab.empty());
    } else {
        b.push_str(
            "<table>\n<thead><tr><th>Username</th><th>Registered</th>\
             <th class=\"key\">Device key</th><th></th></tr></thead>\n<tbody>\n",
        );
        for a in rows {
            let actions = match tab {
                Tab::Waiting => format!(
                    "{}{}",
                    button(a.id, "approve", "Approve", "primary", &csrf),
                    button(a.id, "reject", "Reject", "danger", &csrf)
                ),
                Tab::Approved => button(a.id, "disable", "Disable", "danger", &csrf),
                Tab::Disabled => button(a.id, "enable", "Enable", "link", &csrf),
            };
            let _ = writeln!(
                b,
                "<tr><td class=\"user\">@{}</td><td class=\"when\"><time title=\"{}\">{}</time></td>\
                 <td class=\"key\">{}</td><td class=\"actions\">{actions}</td></tr>",
                esc(a.username.as_str()),
                date(a.created_at),
                ago(now, a.created_at),
                fingerprint(&a.device_key),
            );
        }
        b.push_str("</tbody>\n</table>\n");
    }
    b.push_str("</main>\n");
    shell(&b)
}

/// One action button in its own form. `csrf` is already escaped.
fn button(id: i64, action: &str, label: &str, class: &str, csrf: &str) -> String {
    let class = if class.is_empty() {
        String::new()
    } else {
        format!(" class=\"{class}\"")
    };
    format!(
        "<form method=\"post\" action=\"/admin/accounts/{id}/{action}\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button type=\"submit\"{class}>{label}</button></form>"
    )
}

/// HTML-escapes text for element content and quoted attributes.
pub(super) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A short device-key fingerprint: the first 8 bytes of SHA-256, hex in groups of 4.
pub(super) fn fingerprint(key: &DeviceKey) -> String {
    let digest = crypto::sha256(&[key.as_bytes()]);
    let hex = data_encoding::HEXLOWER.encode(&digest[..8]);
    hex.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `YYYY-MM-DD HH:MM UTC` for Unix seconds.
pub(super) fn date(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// How long ago `then` was: `just now`, `5 min ago`, `2 h ago`, `3 d ago`; a month or
/// more (or a time in the future) shows the date.
pub(super) fn ago(now: i64, then: i64) -> String {
    let d = now - then;
    match d {
        ..0 => date(then),
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86_400 => format!("{} h ago", d / 3600),
        86_400..2_592_000 => format!("{} d ago", d / 86_400),
        _ => date(then),
    }
}

/// Decimal bytes: `0 B`, `950 KB`, `1.2 GB`.
pub(super) fn bytes(n: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n.max(0) as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 || v >= 100.0 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markup() {
        assert_eq!(
            esc(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn formats_dates_and_sizes() {
        assert_eq!(date(0), "1970-01-01 00:00 UTC");
        assert_eq!(date(1_763_000_000), "2025-11-13 02:13 UTC");
        assert_eq!(date(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1_200_000_000), "1.2 GB");
        assert_eq!(bytes(250_000_000), "250 MB");
    }

    #[test]
    fn fingerprint_is_short_and_stable() {
        let f = fingerprint(&DeviceKey([4; 65]));
        assert_eq!(f.len(), 19);
        assert_eq!(f, fingerprint(&DeviceKey([4; 65])));
        assert_ne!(f, fingerprint(&DeviceKey([5; 65])));
    }

    fn row(id: i64, name: &str) -> AccountRow {
        AccountRow {
            id,
            username: synk_proto::username::Username::parse(name).expect("username"),
            device_key: DeviceKey([4; 65]),
            status: AccountStatus::Pending,
            created_at: 1_000,
        }
    }

    fn page_of(tab: Tab, rows: &[AccountRow]) -> String {
        let counts = Counts {
            pending: 2,
            approved: 5,
            disabled: 1,
            rejected: 0,
            active_holds: 1,
            held_bytes: 41_000_000,
        };
        dashboard("tok", &counts, tab, rows, Some("files.example"), 8_200)
    }

    #[test]
    fn unknown_tabs_fall_back_to_waiting() {
        assert_eq!(Tab::parse(None), Tab::Waiting);
        assert_eq!(Tab::parse(Some("waiting")), Tab::Waiting);
        assert_eq!(Tab::parse(Some("approved")), Tab::Approved);
        assert_eq!(Tab::parse(Some("disabled")), Tab::Disabled);
        assert_eq!(Tab::parse(Some("rejected")), Tab::Waiting);
        assert_eq!(Tab::parse(Some("")), Tab::Waiting);
        assert_eq!(Tab::parse(Some("<script>")), Tab::Waiting);
    }

    #[test]
    fn each_tab_renders_its_actions() {
        let rows = [row(7, "amina")];
        let w = page_of(Tab::Waiting, &rows);
        assert!(w.contains("/admin/accounts/7/approve") && w.contains("/admin/accounts/7/reject"));
        assert!(!w.contains("/disable") && !w.contains("/enable"));
        let a = page_of(Tab::Approved, &rows);
        assert!(a.contains("/admin/accounts/7/disable"));
        assert!(!a.contains("/approve") && !a.contains("/reject") && !a.contains("/enable"));
        let d = page_of(Tab::Disabled, &rows);
        assert!(d.contains("/admin/accounts/7/enable"));
        assert!(!d.contains("/disable") && !d.contains("/approve") && !d.contains("/reject"));
        for p in [w, a, d] {
            assert!(p.contains("name=\"csrf\" value=\"tok\""));
            assert!(p.contains("@amina") && p.contains("2 h ago"));
            assert!(p.contains("action=\"/admin/logout\""));
            assert!(p.contains("files.example"));
        }
    }

    #[test]
    fn tabs_show_counts_and_mark_the_current_one() {
        let p = page_of(Tab::Approved, &[]);
        assert!(p.contains("<a href=\"/admin?tab=approved\" aria-current=\"page\">Approved"));
        assert!(p.contains("<a href=\"/admin?tab=waiting\">Waiting<span class=\"n\">2</span>"));
        assert!(p.contains("2 waiting · 5 approved · 1 disabled · 1 hold · 41.0 MB held"));
        assert_eq!(p.matches("aria-current").count(), 1);
        assert!(p.contains("No approved accounts yet."));
        assert!(
            page_of(Tab::Waiting, &[]).contains("No one is waiting. New accounts appear here.")
        );
        assert!(page_of(Tab::Disabled, &[]).contains("No disabled accounts."));
        assert!(!page_of(Tab::Waiting, &[]).contains("<table"));
    }

    #[test]
    fn rejected_count_stays_in_the_stats_when_there_are_any() {
        let counts = Counts {
            rejected: 3,
            ..Counts::default()
        };
        let p = dashboard("t", &counts, Tab::Waiting, &[], None, 0);
        assert!(p.contains("0 disabled · 3 rejected · 0 holds"));
        assert!(!p.contains("class=\"domain\""));
    }

    #[tokio::test]
    async fn dashboard_escapes_values() {
        let counts = Counts::default();
        let p = dashboard(
            "\"><b>",
            &counts,
            Tab::Waiting,
            &[row(1, "bob")],
            Some("<i>x</i>"),
            0,
        );
        assert!(!p.contains("<b>") && !p.contains("<i>"));
        assert!(p.contains("&quot;&gt;&lt;b&gt;") && p.contains("&lt;i&gt;x"));
        let e = error_body("<script>alert(1)</script>").await;
        assert!(!e.contains("<script>") && e.contains("&lt;script&gt;"));
    }

    async fn error_body(message: &str) -> String {
        let res = error(StatusCode::FORBIDDEN, message);
        let body = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .expect("body");
        String::from_utf8(body.to_vec()).expect("utf8")
    }

    #[test]
    fn relative_times() {
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(1_000, 700), "5 min ago");
        assert_eq!(ago(10_000, 2_800), "2 h ago");
        assert_eq!(ago(300_000, 0), "3 d ago");
        assert_eq!(ago(5_000_000, 0), "1970-01-01 00:00 UTC");
        assert_eq!(ago(0, 5), "1970-01-01 00:00 UTC");
    }

    #[tokio::test]
    async fn pages_have_no_scripts_or_inline_styles() {
        let page = login("tok", Some("<b>"));
        assert!(page.contains("&lt;b&gt;"));
        assert!(page.contains("Sign in") && page.contains("name=\"username\""));
        let all = [
            page,
            page_of(Tab::Waiting, &[row(1, "abc")]),
            page_of(Tab::Approved, &[]),
            error_body("x").await,
        ];
        for p in all {
            assert!(!p.contains("<script"));
            assert!(!p.contains("style="));
            assert!(!p.contains("http://") && !p.contains("https://"));
            assert!(p.contains("<link rel=\"icon\" href=\"/admin/favicon.svg\""));
        }
    }
}
