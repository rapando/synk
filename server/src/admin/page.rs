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
        "<h1>Synk admin</h1>\n<p class=\"notice\">{}</p>\n<p><a href=\"/admin\">Back</a></p>\n",
        esc(message)
    );
    html(status, shell(&body))
}

fn shell(body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta name=\"referrer\" content=\"no-referrer\">\n\
         <title>Synk admin</title>\n<link rel=\"stylesheet\" href=\"/admin/admin.css\">\n\
         <link rel=\"icon\" href=\"/admin/favicon.svg\" type=\"image/svg+xml\">\n\
         </head>\n<body>\n<main>\n{body}</main>\n</body>\n</html>\n"
    )
}

/// The login form. `csrf` is the double-submit token also set as a cookie.
pub(super) fn login(csrf: &str, message: Option<&str>) -> String {
    let mut b = String::from("<h1>Synk admin</h1>\n");
    if let Some(m) = message {
        let _ = writeln!(b, "<p class=\"notice\" role=\"alert\">{}</p>", esc(m));
    }
    let _ = write!(
        b,
        "<form class=\"login\" method=\"post\" action=\"/admin/login\">\n\
         <input type=\"hidden\" name=\"csrf\" value=\"{}\">\n\
         <label for=\"username\">Username</label>\n\
         <input id=\"username\" name=\"username\" value=\"{}\" readonly autocomplete=\"username\">\n\
         <label for=\"password\">Password</label>\n\
         <input id=\"password\" name=\"password\" type=\"password\" required autofocus \
         autocomplete=\"current-password\">\n\
         <button type=\"submit\">Log in</button>\n</form>\n",
        esc(csrf),
        super::ADMIN_USERNAME,
    );
    shell(&b)
}

/// The dashboard.
pub(super) fn dashboard(
    csrf: &str,
    counts: &Counts,
    waiting: &[AccountRow],
    accounts: &[AccountRow],
) -> String {
    let csrf = esc(csrf);
    let mut b = String::new();
    let _ = write!(
        b,
        "<header>\n<h1><img src=\"/admin/favicon.svg\" width=\"24\" height=\"24\" alt=\"\">\
         Synk admin</h1>\n\
         <form method=\"post\" action=\"/admin/logout\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button type=\"submit\" class=\"quiet\">Log out</button></form>\n</header>\n"
    );
    let _ = writeln!(
        b,
        "<p class=\"counts\">Accounts: {} waiting · {} approved · {} rejected · {} disabled \
         · Holds: {} active, {} held</p>",
        counts.pending,
        counts.approved,
        counts.rejected,
        counts.disabled,
        counts.active_holds,
        bytes(counts.held_bytes),
    );

    b.push_str("<section>\n<h2>Waiting for approval</h2>\n");
    if waiting.is_empty() {
        b.push_str("<p class=\"muted\">Nobody is waiting.</p>\n");
    } else {
        b.push_str(
            "<table>\n<thead><tr><th>Username</th><th>Registered</th><th>Device key</th>\
             <th></th></tr></thead>\n<tbody>\n",
        );
        for a in waiting {
            let _ = writeln!(
                b,
                "<tr><td>@{}</td><td>{}</td><td><code>{}</code></td><td class=\"actions\">{}{}</td></tr>",
                esc(a.username.as_str()),
                date(a.created_at),
                fingerprint(&a.device_key),
                button(a.id, "approve", "Approve", "", &csrf),
                button(a.id, "reject", "Reject", "danger", &csrf),
            );
        }
        b.push_str("</tbody>\n</table>\n");
    }
    b.push_str("</section>\n");

    b.push_str("<section>\n<h2>Accounts</h2>\n");
    if accounts.is_empty() {
        b.push_str("<p class=\"muted\">No approved accounts yet.</p>\n");
    } else {
        b.push_str(
            "<table>\n<thead><tr><th>Username</th><th>Status</th><th>Registered</th>\
             <th></th></tr></thead>\n<tbody>\n",
        );
        for a in accounts {
            let (status, action) = match a.status {
                AccountStatus::Disabled => (
                    "<span class=\"off\">Disabled</span>",
                    button(a.id, "enable", "Enable", "", &csrf),
                ),
                _ => (
                    "Approved",
                    button(a.id, "disable", "Disable", "danger", &csrf),
                ),
            };
            let _ = writeln!(
                b,
                "<tr><td>@{}</td><td>{status}</td><td>{}</td><td class=\"actions\">{action}</td></tr>",
                esc(a.username.as_str()),
                date(a.created_at),
            );
        }
        b.push_str("</tbody>\n</table>\n");
    }
    b.push_str("</section>\n");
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

    #[test]
    fn pages_have_no_scripts_or_inline_styles() {
        let page = login("tok", Some("<b>"));
        assert!(page.contains("&lt;b&gt;"));
        for p in [page, dashboard("tok", &Counts::default(), &[], &[])] {
            assert!(!p.contains("<script"));
            assert!(!p.contains("style="));
            assert!(!p.contains("http://") && !p.contains("https://"));
            assert!(p.contains("<link rel=\"icon\" href=\"/admin/favicon.svg\""));
        }
    }
}
