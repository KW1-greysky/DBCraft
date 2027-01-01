// The light/dark slider and the download button for the visitor's system.
"use strict";

for (const box of document.querySelectorAll(".compare")) {
  const range = box.querySelector("input");
  const show = () => box.style.setProperty("--cut", range.value + "%");
  range.addEventListener("input", show);
  show();
}

const agent = navigator.userAgent;
// Phones and tablets get the list, not a desktop package.
const os = /Android|iPhone|iPad|Mobile/.test(agent) || (/Mac/.test(agent) && navigator.maxTouchPoints > 1)
  ? null
  : /Mac/.test(agent) ? "mac" : /Windows/.test(agent) ? "win" : /Linux/.test(agent) ? "linux" : null;
// All three stay visible; the visitor's own system is highlighted.
for (const button of document.querySelectorAll(`[data-os="${os}"]`)) button.classList.add("primary");

// Click a screenshot to see it large; Esc or another click closes it.
const large = document.createElement("dialog");
large.className = "large";
const full = document.createElement("img");
const close = document.createElement("button");
close.append(full);
large.append(close);
document.body.append(large);
large.addEventListener("click", () => large.close());
for (const img of document.querySelectorAll(".shot img")) {
  const open = document.createElement("button");
  open.type = "button";
  open.className = "zoom";
  open.setAttribute("aria-label", (document.documentElement.lang === "de" ? "Vergrößern: " : "Enlarge: ") + img.alt);
  img.closest("picture").before(open);
  open.append(img.closest("picture"));
  open.addEventListener("click", () => {
    full.src = img.currentSrc;
    full.alt = img.alt;
    large.showModal();
  });
}
