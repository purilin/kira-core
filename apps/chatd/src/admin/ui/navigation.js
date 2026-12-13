"use strict";

(() => {
  const narrow = matchMedia("(max-width: 760px)");
  const sidebar = document.querySelector(".sidebar");
  const workspace = document.querySelector(".workspace");
  function drawer(open) {
    document.body.classList.toggle("menu-shown", open);
    $("nav-shade").hidden = !open;
    $("menu-open").setAttribute("aria-expanded", String(open));
    workspace.inert = open;
    sidebar.inert = narrow.matches && !open;
    if (open) sidebar.querySelector("[aria-current]")?.focus();
  }
  $("menu-open").onclick = () => drawer(true);
  $("nav-shade").onclick = () => drawer(false);
  sidebar.addEventListener("click", event => {
    if (event.target.closest("a, button")) drawer(false);
  });
  narrow.addEventListener("change", () => drawer(false));
  window.addEventListener("hashchange", () => drawer(false));
  drawer(false);

  const dialog = $("quick");
  const input = $("quick-query");
  const results = $("quick-results");
  let selected = 0;
  function highlight(index) {
    const rows = results.querySelectorAll("button");
    if (!rows.length) return;
    selected = (index + rows.length) % rows.length;
    rows.forEach((row,i) => row.classList.toggle("highlight", i === selected));
    rows[selected].scrollIntoView({block:"nearest"});
  }
  function search() {
    const query = input.value.trim().toLowerCase();
    const entries = Object.entries(views).map(([id,[title,description]]) => ({
      title, description, id, keywords:[title,description,id,settingsLinks.find(link=>link.id===id)?.keywords].join(" "), symbol:document.querySelector('a[data-view="'+id+'"] use').getAttribute("href").slice(3)
    }));
    if (query) entries.push(...settingIndex());
    const matches = entries.filter(item => settingMatches(query, item.keywords || [item.title,item.description,item.id].join(" ")));
    results.replaceChildren(...matches.map(item => {
      const row = button("", "", () => {
        dialog.close();
        if (item.group) {
          openSettings(item.group, item.section, item.path, !item.path);
          return;
        }
        location.hash = item.id;
        window.scrollTo(0,0);
      });
      const label = el("span");
      label.append(el("strong","",item.title),el("small","",item.description));
      row.append(icon(item.symbol),label,icon("arrow"));
      return row;
    }));
    if (!matches.length) results.append(el("p","timeline-empty","没有匹配的页面或设置"));
    highlight(0);
  }
  $("quick-open").onclick = () => {
    if (!state.config) return;
    drawer(false);
    dialog.showModal();
    input.value = "";
    input.focus();
    search();
  };
  $("quick-close").onclick = () => dialog.close();
  input.oninput = search;
  input.onkeydown = event => {
    if (event.isComposing) return;
    if (event.key === "Enter") {
      // Focus moves into the chosen editor before the key's default action runs.
      event.preventDefault();
      results.querySelector(".highlight")?.click();
      return;
    }
    if (["ArrowDown","ArrowUp"].includes(event.key)) {
      event.preventDefault();
      highlight(selected + (event.key === "ArrowDown" ? 1 : -1));
    }
  };
  document.addEventListener("keydown",event => {
    if (event.key === "Escape" && !$("nav-shade").hidden) {
      drawer(false);
      $("menu-open").focus();
    }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k" && !$("connect-dialog").open && !document.querySelector("dialog[open]:not(#quick)")) {
      event.preventDefault();
      if (dialog.open) dialog.close();
      else $("quick-open").click();
    }
  });
})();
