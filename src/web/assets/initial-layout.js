(() => {
    const root = document.documentElement;
    let preference;
    try { preference = localStorage.getItem("librarian.sidebar-collapsed"); } catch {}
    if (preference === "true" || preference === "false") root.dataset.sidebarPreference = preference;
    const collapsed = root.dataset.sidebarPreference == null
        ? matchMedia("(max-width: 42rem)").matches
        : preference === "true";
    root.toggleAttribute("data-sidebar-collapsed", collapsed);
    root.setAttribute("data-initial-layout", "");
})();
