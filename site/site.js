// Synk download page: optional enhancements only. Without this script both cards
// show (Mac, then Android) with primary buttons, and checksums are selectable text.
(function () {
  "use strict";

  // 1. Put the visitor's platform first and keep only its button primary.
  function detectPlatform() {
    var ua = navigator.userAgent || "";
    if (/Android/i.test(ua)) return "android";
    // iPadOS reports "Macintosh" too; a Mac has no multi-touch screen.
    if (/Macintosh|Mac OS X/.test(ua) && !/iPhone|iPad|iPod/.test(ua) &&
        !(navigator.maxTouchPoints > 1)) {
      return "mac";
    }
    return null;
  }

  var platform = detectPlatform();
  var cards = document.querySelectorAll(".card[data-platform]");
  if (platform) {
    for (var i = 0; i < cards.length; i++) {
      var card = cards[i];
      var button = card.querySelector(".button");
      if (card.getAttribute("data-platform") === platform) {
        card.parentNode.insertBefore(card, card.parentNode.firstElementChild);
      } else if (button) {
        button.classList.remove("button-primary");
        button.classList.add("button-secondary");
      }
    }
  }

  // 2. Copy buttons for the SHA-256 checksums.
  function selectText(el) {
    var range = document.createRange();
    range.selectNodeContents(el);
    var selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
  }

  function copied(button) {
    button.textContent = "Copied";
    button.classList.add("is-copied");
    window.setTimeout(function () {
      button.textContent = "Copy";
      button.classList.remove("is-copied");
    }, 2000);
  }

  var buttons = document.querySelectorAll("button.copy[data-copy]");
  for (var j = 0; j < buttons.length; j++) {
    (function (button) {
      var target = document.getElementById(button.getAttribute("data-copy"));
      if (!target) return;
      button.hidden = false;
      button.addEventListener("click", function () {
        var text = target.textContent.trim();
        if (navigator.clipboard && window.isSecureContext) {
          navigator.clipboard.writeText(text).then(function () {
            copied(button);
          }, function () {
            selectText(target);
          });
        } else {
          selectText(target);
        }
      });
    })(buttons[j]);
  }
})();
