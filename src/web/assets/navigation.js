const pagePath = /^(?:\/|\/library\/songs|\/search|\/doctor|\/direct-download|\/discover(?:\/(?:artists|playlists|deezer-albums)\/[A-Za-z0-9_-]+|\/albums\/[A-Za-z0-9_-]+(?:\/\d+\/\d+)?|\/navidrome\/(?:album|playlist)\/[^/]+)?|\/watches(?:\/\d+)?|\/settings(?:\/(?:downloads|appearance|account|navidrome|recommendations))?|\/appearance|\/edit\/\d+)$/;

export function enableNavigation(mountPage) {
    const app = document.querySelector(".app");
    const outlet = app.querySelector("[data-app-view]");
    const search = app.querySelector("#global-search-query").form;
    const status = app.querySelector("[data-navigation-status]");
    const sidebar = app.querySelector("[data-app-sidebar]");
    const toggle = sidebar.querySelector("[data-sidebar-toggle]");
    const watchPanel = sidebar.querySelector("#app-sidebar-watches");
    const primaryLinks = [...sidebar.querySelectorAll(".app-nav [data-ak-nav-item]")];
    const compactViewport = matchMedia("(max-width: 42rem)");
    const sidebarKey = "kanade.sidebar-collapsed";
    const layout = document.documentElement;
    let sidebarPreference = layout.dataset.sidebarPreference;

    function updateSidebarLayout() {
        const collapsed = sidebarPreference == null ? compactViewport.matches : sidebarPreference === "true";
        layout.toggleAttribute("data-sidebar-collapsed", collapsed);
        toggle.setAttribute("aria-expanded", String(!collapsed));
        watchPanel.inert = collapsed;
        for (const link of primaryLinks) {
            if (collapsed) link.title = link.textContent.trim();
            else link.removeAttribute("title");
        }
    }

    toggle.addEventListener("click", () => {
        app.setAttribute("data-sidebar-animate", "");
        sidebarPreference = String(!layout.hasAttribute("data-sidebar-collapsed"));
        try { localStorage.setItem(sidebarKey, sidebarPreference); } catch {}
        updateSidebarLayout();
    });
    compactViewport.addEventListener("change", updateSidebarLayout);
    updateSidebarLayout();

    function hideBrokenCover(image) {
        if (image.matches(".app-watch-cover img")) image.hidden = true;
    }

    sidebar.addEventListener("error", event => hideBrokenCover(event.target), true);
    sidebar.querySelectorAll(".app-watch-cover img").forEach(image => {
        if (image.complete && !image.naturalWidth) hideBrokenCover(image);
    });

    function updateSidebar(nextSidebar) {
        const currentLink = nextSidebar.querySelector('.app-nav [aria-current="page"]');
        for (const link of primaryLinks) {
            if (link.getAttribute("href") === currentLink?.getAttribute("href")) link.setAttribute("aria-current", "page");
            else link.removeAttribute("aria-current");
        }

        const account = sidebar.querySelector(".app-account-name");
        const nextName = nextSidebar.querySelector(".app-account-name")?.textContent;
        if (account && nextName != null && account.textContent !== nextName) account.textContent = nextName;

        const nextWatches = nextSidebar.querySelector("[data-app-watches][data-watches-loaded]");
        if (!nextWatches) {
            sidebar.querySelector('[data-app-watches] [aria-current="page"]')?.removeAttribute("aria-current");
            return;
        }
        updateWatches(nextWatches);
    }

    function updateWatches(nextWatches) {
        const watches = sidebar.querySelector("[data-app-watches]");
        const offset = watches.scrollTop;
        const list = watches.querySelector(".app-watch-nav > ul");
        const nextList = nextWatches.querySelector(".app-watch-nav > ul");
        if (list && nextList) {
            if (list.isEqualNode(nextList)) return;
            const focused = list.contains(document.activeElement) && document.activeElement.getAttribute("href");
            list.replaceWith(nextList);
            if (focused) nextList.querySelector(`a[href="${CSS.escape(focused)}"]`)?.focus({ preventScroll: true });
            watches.scrollTop = offset;
        } else {
            watches.replaceWith(nextWatches);
            nextWatches.scrollTop = offset;
        }
    }
    let request;
    let watchRequest;
    let inFlightMethod;
    let sequence = 0;
    let current = 0;
    const scroll = new Map();
    history.scrollRestoration = "manual";
    history.replaceState({ ...history.state, kanadeEntry: current }, "");

    function report(text = "") {
        status.textContent = text;
        status.classList.toggle("ak-visually-hidden", !text);
    }

    function scrollToTarget(url, fallback = 0) {
        let id;
        try { id = decodeURIComponent(url.hash.slice(1)); } catch {}
        const target = id && document.getElementById(id);
        if (target) {
            if (target.hasAttribute("tabindex")) target.focus({ preventScroll: true });
            target.scrollIntoView();
        } else {
            window.scrollTo({ top: fallback, behavior: "instant" });
        }
    }

    async function navigate(url, { method = "GET", body, pop, refresh = false } = {}) {
        if (refresh && request) return;
        request?.abort();
        const controller = new AbortController();
        request = controller;
        inFlightMethod = method;
        report();
        outlet.setAttribute("aria-busy", "true");
        const previous = current;
        scroll.set(previous, window.scrollY);
        try {
            const response = await fetch(url, {
                method, body, headers: { Accept: "text/html" },
                signal: AbortSignal.any([controller.signal, AbortSignal.timeout(url.pathname === "/direct-download/preview" ? 310000 : 35000)]),
            });
            const target = new URL(response.url);
            if (target.origin === location.origin && target.pathname === "/login") {
                location.assign(target);
                return;
            }
            if (response.status === 401) {
                location.assign(`/login?${new URLSearchParams({ next: location.pathname + location.search })}`);
                return;
            }
            if (target.origin !== location.origin || !response.headers.get("Content-Type")?.startsWith("text/html")) {
                throw new Error("Expected a kanade page");
            }
            if (!response.redirected) target.hash = url.hash;
            const doc = new DOMParser().parseFromString(await response.text(), "text/html");
            const nextView = doc.querySelector(".app > [data-app-view]");
            const nextSidebar = doc.querySelector(".app > [data-app-sidebar]");
            if (request !== controller) return;
            if (!nextView || !nextSidebar) throw new Error("Missing kanade page content");
            if (!refresh || !sidebar.contains(document.activeElement)) updateSidebar(nextSidebar);
            if (!refresh) search.elements.q.value = doc.querySelector("#global-search-query").value;
            outlet.replaceChildren(...nextView.childNodes);
            document.title = doc.title;
            app.dataset.akTheme = doc.querySelector(".app").dataset.akTheme;
            document.querySelector('meta[name="color-scheme"]').content =
                doc.querySelector('meta[name="color-scheme"]').content;
            if (pop !== undefined) {
                current = pop ?? ++sequence;
                history.replaceState({ ...history.state, kanadeEntry: current }, "", target);
            } else if (!refresh) {
                const address = method === "POST" && !response.redirected ? location.href : target;
                current = ++sequence;
                history.pushState({ kanadeEntry: current }, "", address);
            }
            mountPage();
            window.dispatchEvent(new Event("kanade:navigated"));
            if (!refresh) {
                const heading = outlet.querySelector("[data-nav-focus]") ?? outlet.querySelector("main h1") ?? outlet.querySelector("main");
                if (heading) {
                    if (!heading.matches("[data-nav-focus]")) heading.tabIndex = -1;
                    heading.focus({ preventScroll: true });
                }
                if (pop !== undefined && scroll.has(current)) {
                    window.scrollTo({ top: scroll.get(current), behavior: "instant" });
                } else {
                    scrollToTarget(target);
                }
            } else {
                window.scrollTo({ top: scroll.get(previous), behavior: "instant" });
            }
        } catch (error) {
            if (!controller.signal.aborted) report("Could not open that page. Try again.");
        } finally {
            if (request === controller) {
                request = undefined;
                inFlightMethod = undefined;
                outlet.removeAttribute("aria-busy");
            }
        }
    }

    window.addEventListener("click", event => {
        if (event.defaultPrevented || event.button || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
        const link = event.target.closest?.("a[href]");
        if (!link || link.hasAttribute("download") || (link.target && link.target !== "_self")) return;
        const url = new URL(link.href, location.href);
        if (url.origin !== location.origin || !pagePath.test(url.pathname)) return;
        event.preventDefault();
        if (url.pathname === location.pathname && url.search === location.search && url.hash) {
            request?.abort();
            scroll.set(current, window.scrollY);
            current = ++sequence;
            history.pushState({ kanadeEntry: current }, "", url);
            scrollToTarget(url);
            return;
        }
        void navigate(url);
    });

    window.addEventListener("submit", event => {
        if (event.defaultPrevented) return;
        const form = event.target;
        if (form.matches("[data-native-submit]") || (!outlet.contains(form) && form !== search)) return;
        const button = event.submitter;
        const method = (button?.getAttribute("formmethod") || form.method).toUpperCase();
        const target = button?.getAttribute("formtarget") || form.target;
        const url = new URL(button?.getAttribute("formaction") || form.action, location.href);
        if (url.origin !== location.origin || (target && target !== "_self") || !["GET", "POST"].includes(method)) return;
        if (method === "GET" && !pagePath.test(url.pathname)) return;
        event.preventDefault();
        if (method === "POST" && inFlightMethod === "POST") return;
        const formData = new FormData(form, button);
        const params = new URLSearchParams();
        for (const [key, value] of formData) params.append(key, typeof value === "string" ? value : value.name);
        if (method === "GET") {
            url.search = params;
            void navigate(url);
        } else {
            const multipart = (button?.getAttribute("formenctype") || form.enctype) === "multipart/form-data";
            void navigate(url, { method, body: multipart ? formData : params });
        }
    });

    window.addEventListener("popstate", event => {
        void navigate(new URL(location.href), { pop: event.state?.kanadeEntry ?? null });
    });
    window.addEventListener("kanade:refresh-view", () => {
        void navigate(new URL(location.href), { refresh: true });
    });
    window.addEventListener("kanade:watch-played", async () => {
        watchRequest?.abort();
        const controller = new AbortController();
        watchRequest = controller;
        try {
            const response = await fetch("/watches/sidebar", {
                signal: AbortSignal.any([controller.signal, AbortSignal.timeout(5000)]),
            });
            if (!response.ok) return;
            const doc = new DOMParser().parseFromString(await response.text(), "text/html");
            const watches = doc.querySelector("[data-app-watches][data-watches-loaded]");
            if (!watches || controller.signal.aborted) return;
            for (const link of watches.querySelectorAll("a[href]")) {
                if (link.getAttribute("href") === location.pathname) link.setAttribute("aria-current", "page");
            }
            updateWatches(watches);
        } catch {
            // Keep the current list until navigation or the next playback refresh.
        } finally {
            if (watchRequest === controller) watchRequest = undefined;
        }
    });
}
