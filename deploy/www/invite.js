// Invite link fallback page (https://<domain>/i/<token> or /i#<token>).
// The token stays in this page: it is never sent in a request, stored, or logged.
(function () {
  "use strict";

  var TOKEN = /^[A-Za-z0-9_-]{16,128}$/;
  var token = null;
  var m = /^\/i\/([^/?#]+)\/?$/.exec(window.location.pathname);
  if (m && TOKEN.test(m[1])) {
    token = m[1];
  } else if (window.location.hash.length > 1 && TOKEN.test(window.location.hash.slice(1))) {
    token = window.location.hash.slice(1);
  }

  // Take the token out of the address bar and this history entry.
  try {
    window.history.replaceState(null, "", "/i");
  } catch (e) {
    /* ignore */
  }

  var status = document.getElementById("status");
  var open = document.getElementById("open");
  var download = document.getElementById("download");

  var url = document.body.getAttribute("data-download-url") || "";
  if (/^https:\/\//.test(url)) {
    download.href = url;
    download.hidden = false;
  }

  if (!token) {
    status.textContent = "This invite link is incomplete. Ask for a new link.";
    return;
  }

  var appLink = "synk://i/" + token;
  open.href = appLink;
  open.hidden = false;
  // Try to open the app straight away; the button stays for browsers that block it.
  window.location.href = appLink;
})();
