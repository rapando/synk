//! HTML for the admin dashboard. No scripts, no inline styles, no external resources
//! (the CSP forbids them); every value is escaped.

use std::fmt::Write as _;

use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use synk_proto::api::AccountStatus;
use synk_proto::identity::DeviceKey;
use synk_proto::ids::DeviceFingerprint;

use crate::crypto;
use crate::db::admin::{AccountRow, Counts};
use crate::db::recovery::{Party, RequestRow};
use crate::db::transfer_reports::ReportRow;
use synk_proto::api::RecoveryStatus;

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
    /// Rejected accounts.
    Rejected,
    /// Username-recovery requests.
    Recoveries,
}

impl Tab {
    /// The tab named by the `tab` query value; anything unknown is [`Tab::Waiting`].
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("approved") => Self::Approved,
            Some("disabled") => Self::Disabled,
            Some("rejected") => Self::Rejected,
            Some("recoveries") => Self::Recoveries,
            _ => Self::Waiting,
        }
    }

    /// The `tab` query value.
    fn key(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Approved => "approved",
            Self::Disabled => "disabled",
            Self::Rejected => "rejected",
            Self::Recoveries => "recoveries",
        }
    }

    /// The account status listed under this tab (the Recoveries tab lists no accounts;
    /// the value is not used for it).
    pub(super) fn status(self) -> AccountStatus {
        match self {
            Self::Waiting => AccountStatus::Pending,
            Self::Approved => AccountStatus::Approved,
            Self::Disabled => AccountStatus::Disabled,
            Self::Rejected | Self::Recoveries => AccountStatus::Rejected,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::Approved => "Approved",
            Self::Disabled => "Disabled",
            Self::Rejected => "Rejected",
            Self::Recoveries => "Recoveries",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            Self::Waiting => "No one is waiting. New accounts appear here.",
            Self::Approved => "No approved accounts yet.",
            Self::Disabled => "No disabled accounts.",
            Self::Rejected => "No rejected accounts.",
            Self::Recoveries => "No recovery requests are open.",
        }
    }
}

/// The right-hand side of the brand row: the domain, one navigation link, log out.
/// `csrf` is already escaped.
fn header_end(csrf: &str, domain: Option<&str>, nav: (&str, &str)) -> String {
    let mut end = String::new();
    if let Some(d) = domain {
        let _ = writeln!(end, "<span class=\"domain\">{}</span>", esc(d));
    }
    let _ = writeln!(end, "<a href=\"{}\">{}</a>", nav.0, nav.1);
    let _ = writeln!(
        end,
        "<form method=\"post\" action=\"/admin/logout\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button type=\"submit\" class=\"link\">Log out</button></form>"
    );
    format!("<div class=\"hend\">{end}</div>\n")
}

/// What the Recoveries tab shows.
pub(super) struct Recoveries<'a> {
    /// Open requests (also the tab's count).
    pub open: &'a [RequestRow],
    /// The last decided requests.
    pub history: &'a [RequestRow],
}

/// The dashboard: `rows` are the accounts of `tab` (empty for the Recoveries tab, which
/// shows `recoveries` instead); `open_recoveries` is the Recoveries tab's count; `domain`
/// is the public domain, if configured; `now` is Unix seconds (for "2 h ago").
#[allow(clippy::too_many_arguments)]
pub(super) fn dashboard(
    csrf: &str,
    counts: &Counts,
    tab: Tab,
    rows: &[AccountRow],
    open_recoveries: i64,
    recoveries: Option<&Recoveries<'_>>,
    domain: Option<&str>,
    now: i64,
) -> String {
    let csrf = esc(csrf);
    let mut b = header(Some(&header_end(
        &csrf,
        domain,
        ("/admin/transfers", "Transfers"),
    )));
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
        (Tab::Rejected, counts.rejected),
        (Tab::Recoveries, open_recoveries),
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

    if tab == Tab::Recoveries {
        recoveries_section(&mut b, &csrf, recoveries, now);
    } else if rows.is_empty() {
        let _ = writeln!(b, "<p class=\"empty\">{}</p>", tab.empty());
    } else {
        b.push_str(
            "<table class=\"cards\">\n<thead><tr><th>Username</th><th>Registered</th>\
             <th class=\"key\">Device key</th><th class=\"key\">Reports</th><th></th></tr></thead>\n<tbody>\n",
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
                Tab::Rejected | Tab::Recoveries => String::new(),
            };
            let actions = format!(
                "{actions}<a class=\"danger\" href=\"/admin/accounts/{}/confirm-delete\">Delete</a>",
                a.id
            );
            let _ = writeln!(
                b,
                "<tr><td class=\"user\">@{}</td><td class=\"when\"><time title=\"{}\">{}</time></td>\
                 <td class=\"key\">{}</td><td class=\"key\">{}</td>\
                 <td class=\"actions\">{actions}</td></tr>",
                esc(a.username.as_str()),
                date(a.created_at),
                ago(now, a.created_at),
                fingerprint(&a.device_key),
                reports_cell(a),
            );
        }
        b.push_str("</tbody>\n</table>\n");
    }
    b.push_str("</main>\n");
    shell(&b)
}

/// The comparison of a recovery request's device with the username's current owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Both fingerprints are on record and equal.
    Same,
    /// Both are on record and differ.
    Different,
    /// The owner (or the request) has no fingerprint on record.
    NoRecord,
    /// The username has no active owner any more.
    NoOwner,
}

/// Compares the requesting device with the current owner.
pub(super) fn verdict(r: &RequestRow) -> Verdict {
    let Some(owner) = &r.owner else {
        return Verdict::NoOwner;
    };
    match (&owner.party.fingerprint, &r.requester.fingerprint) {
        (Some(a), Some(b)) if a == b => Verdict::Same,
        (Some(_), Some(_)) => Verdict::Different,
        _ => Verdict::NoRecord,
    }
}

/// The first 8 hex characters of a device fingerprint.
fn short_fp(f: &DeviceFingerprint) -> String {
    data_encoding::HEXLOWER.encode(&f.as_bytes()[..4])
}

fn dd(value: &Option<String>) -> String {
    match value.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => format!("<dd>{}</dd>", esc(v)),
        None => "<dd class=\"none\">unknown</dd>".to_owned(),
    }
}

/// One device's fields. `extra` is already-escaped `<dt>/<dd>` rows.
fn device_block(title: &str, p: &Party, extra: &str) -> String {
    let fp = match &p.fingerprint {
        Some(f) => format!("<dd class=\"mono\">{}</dd>", short_fp(f)),
        None => "<dd class=\"none\">none on record</dd>".to_owned(),
    };
    format!(
        "<section class=\"dev\"><h3>{}</h3><dl>\
         <dt>Platform</dt>{}<dt>Model</dt>{}<dt>OS</dt>{}<dt>Name</dt>{}\
         <dt>Fingerprint</dt>{fp}{extra}</dl></section>",
        esc(title),
        dd(&p.platform),
        dd(&p.model),
        dd(&p.os),
        dd(&p.name),
    )
}

fn owner_block(r: &RequestRow) -> String {
    match &r.owner {
        Some(o) => device_block(
            "Current owner",
            &o.party,
            &format!(
                "<dt>Registered</dt><dd><time title=\"{}\">{}</time></dd>\
                 <dt>Last login</dt><dd><time title=\"{}\">{}</time></dd>",
                date(o.registered_at),
                date(o.registered_at),
                date(o.last_login_at),
                date(o.last_login_at),
            ),
        ),
        None => "<section class=\"dev\"><h3>Current owner</h3>\
                 <p class=\"muted\">Nobody owns this username now.</p></section>"
            .to_owned(),
    }
}

/// The verdict line of a request (`name` is the unescaped username).
fn verdict_html(v: Verdict, name: &str) -> String {
    let name = esc(name);
    match v {
        Verdict::Same => "<p class=\"verdict same\">Same device: the fingerprint matches the \
                          one stored when the username registered.</p>"
            .to_owned(),
        Verdict::Different => format!(
            "<p class=\"verdict different\" role=\"alert\">Different device \u{2014} the \
             fingerprint does not match the one stored when @{name} registered. Approve only \
             if you know this is the same person.</p>"
        ),
        Verdict::NoRecord => format!(
            "<p class=\"verdict unknown\" role=\"alert\">No fingerprint on record, cannot \
             compare. @{name} registered before fingerprints were stored, or with an older \
             app. Approve only if you know this is the same person.</p>"
        ),
        Verdict::NoOwner => "<p class=\"verdict unknown\" role=\"alert\">This username has no \
                             owner any more (the account was deleted or released). It cannot be \
                             recovered; reject this request or let it expire.</p>"
            .to_owned(),
    }
}

fn recovery_id_hex(id: &synk_proto::ids::RecoveryId) -> String {
    data_encoding::HEXLOWER.encode(id.as_bytes())
}

/// The Recoveries tab: open requests with both devices side by side, then the history.
fn recoveries_section(b: &mut String, csrf: &str, rec: Option<&Recoveries<'_>>, now: i64) {
    let Some(rec) = rec else { return };
    if rec.open.is_empty() {
        b.push_str("<p class=\"empty\">No recovery requests are open.</p>\n");
    }
    for r in rec.open {
        let id = recovery_id_hex(&r.id);
        let v = verdict(r);
        let approve = if v == Verdict::NoOwner {
            String::new()
        } else {
            format!("<a class=\"btn\" href=\"/admin/recoveries/{id}/confirm-approve\">Approve</a>")
        };
        let _ = write!(
            b,
            "<article class=\"rec\">\n<h2>@{name}</h2>\n\
             <p class=\"when\">Requested <time title=\"{abs}\">{rel}</time> ({abs})</p>\n\
             <div class=\"pair\">{owner}{asker}</div>\n{verdict}\n\
             <div class=\"actions\">{approve}\
             <form method=\"post\" action=\"/admin/recoveries/{id}/reject\">\
             <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
             <button type=\"submit\" class=\"danger\">Reject</button></form></div>\n</article>\n",
            name = esc(r.username.as_str()),
            abs = date(r.created_at),
            rel = ago(now, r.created_at),
            owner = owner_block(r),
            asker = device_block("Requesting device", &r.requester, ""),
            verdict = verdict_html(v, r.username.as_str()),
        );
    }
    b.push_str("<h2 class=\"sub\">History</h2>\n");
    if rec.history.is_empty() {
        b.push_str("<p class=\"empty\">No decided requests yet.</p>\n");
        return;
    }
    b.push_str(
        "<table class=\"cards\">\n<thead><tr><th>Username</th><th>Decision</th><th>When</th>\
         <th>Requesting device</th><th class=\"key\">Fingerprint</th></tr></thead>\n<tbody>\n",
    );
    for r in rec.history {
        let outcome = if r.status == RecoveryStatus::Approved {
            "Approved"
        } else {
            "Rejected"
        };
        let when = r.decided_at.unwrap_or(r.created_at);
        let device = [&r.requester.name, &r.requester.model]
            .into_iter()
            .filter_map(|v| v.as_deref().filter(|v| !v.is_empty()))
            .map(esc)
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
        let fp = r.requester.fingerprint.as_ref().map(short_fp);
        let _ = writeln!(
            b,
            "<tr><td class=\"user\">@{}</td><td>{outcome}</td>\
             <td class=\"when\"><time title=\"{}\">{}</time></td><td>{}</td>\
             <td class=\"key\">{}</td></tr>",
            esc(r.username.as_str()),
            date(when),
            ago(now, when),
            if device.is_empty() {
                "unknown".to_owned()
            } else {
                device
            },
            fp.unwrap_or_default(),
        );
    }
    b.push_str("</tbody>\n</table>\n");
}

/// The second step of approving a recovery: repeats both devices and the verdict.
pub(super) fn confirm_approve(csrf: &str, r: &RequestRow, domain: Option<&str>) -> String {
    let csrf = esc(csrf);
    let mut b = header(Some(&header_end(
        &csrf,
        domain,
        ("/admin?tab=recoveries", "Recoveries"),
    )));
    let id = recovery_id_hex(&r.id);
    let v = verdict(r);
    let name = esc(r.username.as_str());
    let _ = write!(
        b,
        "<main>\n<h1>Give @{name} to the requesting device?</h1>\n\
         <p class=\"muted\">The username stays the same, but it will belong to the device that \
         asked. The current owner can no longer log in: its sessions and push token are \
         deleted, and so are held files waiting for it (they were sealed for its old key). \
         Contacts keep @{name} in their lists but see a key change: they must remove and add \
         @{name} again before sending files.</p>\n\
         <div class=\"pair\">{}{}</div>\n{}\n",
        owner_block(r),
        device_block("Requesting device", &r.requester, ""),
        verdict_html(v, r.username.as_str()),
    );
    if v == Verdict::NoOwner {
        b.push_str("<p><a href=\"/admin?tab=recoveries\">Back</a></p>\n</main>\n");
        return shell(&b);
    }
    let _ = write!(
        b,
        "<form class=\"confirm\" method=\"post\" action=\"/admin/recoveries/{id}/approve\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button type=\"submit\" class=\"primary\">Approve @{name}</button> \
         <a href=\"/admin?tab=recoveries\">Cancel</a></form>\n</main>\n"
    );
    shell(&b)
}

/// The account's report count, linking to its Transfers page when not zero.
fn reports_cell(a: &AccountRow) -> String {
    if a.reports == 0 {
        return "0".to_owned();
    }
    format!(
        "<a href=\"/admin/transfers?user={}\">{}</a>",
        esc(a.username.as_str()),
        a.reports
    )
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

/// The second step of deleting an account: says what goes and asks again.
pub(super) fn confirm_delete(
    csrf: &str,
    id: i64,
    username: &str,
    status: AccountStatus,
    domain: Option<&str>,
) -> String {
    let csrf = esc(csrf);
    let mut b = header(Some(&header_end(&csrf, domain, ("/admin", "Accounts"))));
    let _ = write!(
        b,
        "<main>\n<h1>Delete @{name}?</h1>\n\
         <p class=\"muted\">This account is {status}. Deleting it cannot be undone. It ends the \
         device's sessions, removes it from everyone's contacts, and deletes its invites, push \
         token, held files (including the stored encrypted copies) and the transfer reports it \
         sent. The username becomes free for anyone to register at once. The person has to \
         create a new account to use Synk again.</p>\n\
         <form class=\"confirm\" method=\"post\" action=\"/admin/accounts/{id}/delete\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\">\
         <button type=\"submit\" class=\"primary danger-fill\">Delete @{name} for good</button> \
         <a href=\"/admin\">Cancel</a></form>\n</main>\n",
        name = esc(username),
        status = status.as_str(),
    );
    shell(&b)
}

/// The Transfers page query: what to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TransferQuery {
    /// Username filter, normalised (empty: everyone).
    pub user: String,
    /// Rows per page.
    pub size: i64,
    /// Zero-based page.
    pub page: i64,
}

/// Page sizes offered.
pub(super) const PAGE_SIZES: [i64; 4] = [25, 50, 100, 200];
/// Default page size.
pub(super) const DEFAULT_PAGE_SIZE: i64 = 50;

impl TransferQuery {
    /// Reads `user`, `size`, `page` from a query string; anything invalid falls back.
    pub(super) fn parse(query: Option<&str>) -> Self {
        let mut q = Self {
            user: String::new(),
            size: DEFAULT_PAGE_SIZE,
            page: 0,
        };
        for kv in query.unwrap_or("").split('&') {
            let Some((k, v)) = kv.split_once('=') else {
                continue;
            };
            match k {
                "user" => {
                    let v = url_decode(v);
                    q.user = v
                        .trim()
                        .trim_start_matches('@')
                        .chars()
                        .take(64)
                        .collect::<String>()
                        .to_lowercase();
                }
                "size" => {
                    if let Some(n) = v.parse::<i64>().ok().filter(|n| PAGE_SIZES.contains(n)) {
                        q.size = n;
                    }
                }
                "page" => {
                    q.page = v
                        .parse::<i64>()
                        .ok()
                        .filter(|n| (0..100_000).contains(n))
                        .unwrap_or(0)
                }
                _ => {}
            }
        }
        q
    }

    /// The query string for page `page` of this query.
    fn link(&self, page: i64) -> String {
        format!(
            "/admin/transfers?user={}&amp;size={}&amp;page={page}",
            url_encode(&self.user),
            self.size
        )
    }
}

/// Percent-decodes a query value (`+` is a space). Invalid escapes stay as they are.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes a query value.
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `450 ms`, `3.2 s`, `4 m 05 s`, `1 h 02 m`.
pub(super) fn duration(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1000 {
        return format!("{ms} ms");
    }
    let secs = ms / 1000;
    match secs {
        0..10 => format!("{}.{} s", secs, (ms % 1000) / 100),
        10..60 => format!("{secs} s"),
        60..3600 => format!("{} m {:02} s", secs / 60, secs % 60),
        _ => format!("{} h {:02} m", secs / 3600, (secs % 3600) / 60),
    }
}

/// The Transfers page. `rows` has at most `q.size` rows; `more` says another page
/// follows.
pub(super) fn transfers(
    csrf: &str,
    q: &TransferQuery,
    rows: &[ReportRow],
    more: bool,
    domain: Option<&str>,
    now: i64,
) -> String {
    let csrf = esc(csrf);
    let mut b = header(Some(&header_end(&csrf, domain, ("/admin", "Accounts"))));
    b.push_str(DECO_SMALL);
    let _ = write!(
        b,
        "<main>\n<h1>Transfers</h1>\n\
         <p class=\"stats\">File name, type, size, route, speed and outcome, as the apps report \
         them. Contents are never sent to the server. A transfer appears only if a device \
         reported it, so this list can be incomplete. Reports are deleted after the retention \
         period.</p>\n\
         <form class=\"filter\" method=\"get\" action=\"/admin/transfers\">\
         <label for=\"user\">Username</label>\
         <input id=\"user\" name=\"user\" type=\"text\" maxlength=\"64\" value=\"{}\" \
         autocomplete=\"off\">\
         <label for=\"size\">Per page</label><select id=\"size\" name=\"size\">",
        esc(&q.user)
    );
    for n in PAGE_SIZES {
        let sel = if n == q.size { " selected" } else { "" };
        let _ = write!(b, "<option value=\"{n}\"{sel}>{n}</option>");
    }
    b.push_str("</select><button type=\"submit\" class=\"primary\">Filter</button></form>\n");
    if rows.is_empty() {
        b.push_str("<p class=\"empty\">No reported transfers match.</p>\n");
    } else {
        b.push_str(
            "<div class=\"scroll\"><table class=\"flat\">\n<thead><tr><th>Sender</th><th>Receiver</th>\
             <th>File</th><th>Type</th><th>Size</th><th>Route</th><th>Time</th><th>Speed</th>\
             <th>Outcome</th><th>Reported</th></tr></thead>\n<tbody>\n",
        );
        for r in rows {
            let who = |n: &Option<String>| match n {
                Some(n) => format!("@{}", esc(n)),
                None => "unknown".to_owned(),
            };
            let ext = if r.file_ext.is_empty() {
                "-"
            } else {
                r.file_ext.as_str()
            };
            let _ = writeln!(
                b,
                "<tr><td class=\"user\">{}</td><td class=\"user\">{}</td><td class=\"name\">{}</td>\
                 <td class=\"key\">{}</td><td class=\"num\">{}</td><td>{}</td><td class=\"num\">{}</td>\
                 <td class=\"num\">{}/s</td><td>{}</td><td class=\"when\"><time title=\"{}\">{}</time></td></tr>",
                who(&r.sender),
                who(&r.receiver),
                esc(&r.file_name),
                esc(ext),
                bytes(r.size_bytes),
                esc(&r.route),
                duration(r.duration_ms),
                bytes(r.avg_bytes_per_sec),
                esc(&r.outcome),
                date(r.reported_at),
                ago(now, r.reported_at),
            );
        }
        b.push_str("</tbody>\n</table></div>\n");
    }
    if q.page > 0 || more {
        b.push_str("<p class=\"pager\">");
        if q.page > 0 {
            let _ = write!(b, "<a href=\"{}\">Newer</a> ", q.link(q.page - 1));
        }
        if more {
            let _ = write!(b, "<a href=\"{}\">Older</a>", q.link(q.page + 1));
        }
        b.push_str("</p>\n");
    }
    b.push_str("</main>\n");
    shell(&b)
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
            reports: 0,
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
        dashboard(
            "tok",
            &counts,
            tab,
            rows,
            3,
            None,
            Some("files.example"),
            8_200,
        )
    }

    #[test]
    fn unknown_tabs_fall_back_to_waiting() {
        assert_eq!(Tab::parse(None), Tab::Waiting);
        assert_eq!(Tab::parse(Some("waiting")), Tab::Waiting);
        assert_eq!(Tab::parse(Some("approved")), Tab::Approved);
        assert_eq!(Tab::parse(Some("disabled")), Tab::Disabled);
        assert_eq!(Tab::parse(Some("rejected")), Tab::Rejected);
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
        let p = dashboard("t", &counts, Tab::Waiting, &[], 0, None, None, 0);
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
            0,
            None,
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
