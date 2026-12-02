const pagePath = /^(?:\/|\/library\/songs|\/doctor|\/watches(?:\/\d+)?|\/settings(?:\/(?:downloads|appearance))?|\/appearance|\/edit\/\d+)$/;

export function enableNavigation(mountPage) {
    const app = document.querySelector(".app");
    const outlet = app.querySelector("[data-app-view]");
    const status = app.querySelector("[data-navigation-status]");
    let request;
    let inFlightMethod;
    let sequence = 0;
    let current = 0;
    const scroll = new Map();
    history.scrollRestoration = "manual";
    history.replaceState({ ...history.state, audioAuditEntry: current }, "");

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
                signal: AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]),
            });
            const target = new URL(response.url);
            if (target.origin !== location.origin || !response.headers.get("Content-Type")?.startsWith("text/html")) {
                throw new Error("Expected an Audio Audit page");
            }
            if (!response.redirected) target.hash = url.hash;
            const doc = new DOMParser().parseFromString(await response.text(), "text/html");
            const nextView = doc.querySelector(".app > [data-app-view]");
            const nextHeader = doc.querySelector(".app > .app-header");
            if (request !== controller) return;
            if (!nextView || !nextHeader) throw new Error("Missing Audio Audit page content");
            const currentHeader = app.querySelector(".app-header");
            if (!refresh) currentHeader.replaceWith(nextHeader);
            outlet.replaceChildren(...nextView.childNodes);
            document.title = doc.title;
            app.dataset.akTheme = doc.querySelector(".app").dataset.akTheme;
            document.querySelector('meta[name="color-scheme"]').content =
                doc.querySelector('meta[name="color-scheme"]').content;
            if (pop !== undefined) {
                current = pop ?? ++sequence;
                history.replaceState({ ...history.state, audioAuditEntry: current }, "", target);
            } else if (!refresh) {
                const address = method === "POST" && !response.redirected ? location.href : target;
                current = ++sequence;
                history.pushState({ audioAuditEntry: current }, "", address);
            }
            mountPage();
            window.dispatchEvent(new Event("audio-audit:navigated"));
            if (!refresh) {
                const heading = outlet.querySelector("main h1") ?? outlet.querySelector("main");
                if (heading) {
                    heading.tabIndex = -1;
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
            history.pushState({ audioAuditEntry: current }, "", url);
            scrollToTarget(url);
            return;
        }
        void navigate(url);
    });

    window.addEventListener("submit", event => {
        if (event.defaultPrevented) return;
        const form = event.target;
        if (!outlet.contains(form)) return;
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
        void navigate(new URL(location.href), { pop: event.state?.audioAuditEntry ?? null });
    });
    window.addEventListener("audio-audit:refresh-view", () => {
        void navigate(new URL(location.href), { refresh: true });
    });
}
