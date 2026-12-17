"use strict";

// Keep luminance and palette independent so graphs and media controls still honor dark mode.
(() => {
  const root = document.documentElement;
  const drawer = el("dialog","appearance");
  drawer.setAttribute("aria-label","外观设置");
  document.body.append(drawer);
  const palettes = {iris:"鸢尾", tea:"青瓷", rose:"蔷薇", ocean:"深海", amber:"琥珀"};
  const modes = {system:"跟随系统",light:"浅色",dark:"深色"};
  const system = matchMedia("(prefers-color-scheme:dark)");
  let palette = "iris", mode = "system";
  try {
    const savedMode = localStorage.getItem("kira-theme");
    const savedPalette = localStorage.getItem("kira-palette");
    if (Object.hasOwn(modes,savedMode)) mode = savedMode;
    if (Object.hasOwn(palettes,savedPalette)) palette = savedPalette;
  } catch {}
  function apply(save = false) {
    const dark = mode === "system" ? system.matches : mode === "dark";
    root.dataset.theme = dark ? "dark" : "light";
    root.dataset.palette = palette;
    if (save) {
      try {
        localStorage.setItem("kira-theme",mode);
        localStorage.setItem("kira-palette",palette);
      } catch {}
    }
    $("theme").replaceChildren(icon(dark ? "moon" : "sun"));
    $("theme").title = "外观 · "+palettes[palette]+" · "+modes[mode];
    drawer.querySelectorAll("[data-value]").forEach(b=>{
      b.setAttribute("aria-pressed",String(b.dataset.value === (b.dataset.kind === "mode" ? mode : palette)));
    });
    window.dispatchEvent(new Event("console-theme"));
  }
  function choices(kind,entries) {
    const list = el("div","appearance-"+kind);
    for (const [value,name] of Object.entries(entries)) {
      const b = button(name,"",()=>{
        if (kind === "mode") mode = value;
        else palette = value;
        apply(true);
      });
      b.dataset.kind = kind;
      b.dataset.value = value;
      if (kind === "palette") b.prepend(el("span","swatch"));
      list.append(b);
    }
    return list;
  }
  const header = el("div","appearance-header");
  header.append(el("h2","","外观"),button("完成","secondary small",()=>drawer.close()));
  drawer.append(header,el("h3","","明暗模式"),choices("mode",modes),el("h3","","主题色"),choices("palette",palettes),el("p","","即时预览，选择保存在此浏览器。"));
  $("theme").onclick=()=>drawer.showModal();
  drawer.onclick=e=>{
    if (e.target !== drawer) return;
    const r=drawer.getBoundingClientRect();
    if (e.clientX<r.left || e.clientX>r.right || e.clientY<r.top || e.clientY>r.bottom) drawer.close();
  };
  system.addEventListener("change",()=>apply());
  apply();
})();
