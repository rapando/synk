// Synk download page: optional enhancement only. Without this script the checksums
// are still shown in full to assistive tech (and in the hover title); the copy buttons stay hidden.
(function () {
  "use strict";

  // Copy buttons for the SHA-256 checksums.
  function selectText(el) {
    var range = document.createRange();
    range.selectNodeContents(el);
    var selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
  }

  function copied(button) {
    button.textContent = "copied";
    button.classList.add("is-copied");
    window.setTimeout(function () {
      button.textContent = "copy";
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
        var text = target.getAttribute("title") || target.textContent.trim();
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
