import { updateChart } from "./aikyatchi.js";
import { enableNavigation } from "./navigation.js";

let pageController;
let latestDoctorRuns;
let latestActivity;
const doctorPhases = {
    queued_analysis: "Analysis queued",
    analyzing: "Analyzing",
    review: "Awaiting review",
    queued_optimization: "Optimization queued",
    optimizing: "Optimizing",
};

function mountPage() {
    pageController?.abort();
    pageController = new AbortController();
    bindPage(pageController.signal);
}

function bindPage(signal) {
    const timers = new Set();
    signal.addEventListener("abort", () => {
        for (const timer of timers) window.clearTimeout(timer);
        timers.clear();
    }, { once: true });
    const listen = (target, event, handler) => target.addEventListener(event, handler, { signal });
    const setTimeout = (callback, delay) => {
        if (signal.aborted) return;
        const timer = window.setTimeout(() => {
            timers.delete(timer);
            callback();
        }, delay);
        timers.add(timer);
        return timer;
    };
    const clearTimeout = timer => {
        timers.delete(timer);
        window.clearTimeout(timer);
    };
    const setInterval = (callback, delay) => {
        const timer = window.setInterval(callback, delay);
        signal.addEventListener("abort", () => window.clearInterval(timer), { once: true });
    };
    const fetch = (url, options = {}) => window.fetch(url, {
        ...options,
        signal: options.keepalive ? options.signal
            : options.signal ? AbortSignal.any([signal, options.signal]) : signal,
    });
    class ResizeObserver extends window.ResizeObserver {
        constructor(callback) {
            super(callback);
            signal.addEventListener("abort", () => this.disconnect(), { once: true });
        }
    }

    const taskPage = document.querySelector("[data-app-view] [data-task-list]");
    if (taskPage) {
        const renderTasks = taskRenderer(taskPage);
        function renderPageTasks() {
            if (!latestActivity) return;
            const isDownload = taskPage.dataset.taskList === "download";
            const watcher = latestActivity.watcher;
            renderTasks(isDownload ? latestActivity.downloads.map(({ task, cancel_id }) => ({
                ...task, cancelId: cancel_id,
            })) : watcher && (location.pathname === "/watches" || location.pathname === watcher.href) ? [watcher] : []);
        }
        listen(window, "task-activity-updated", renderPageTasks);
        renderPageTasks();
    }
    const artistMetrics = document.querySelector("[data-artist-metrics]");
    if (artistMetrics) {
        void fetch(artistMetrics.dataset.artistMetrics, {
            headers: { Accept: "text/html" },
            signal: AbortSignal.timeout(18000),
        }).then(async response => {
            if (!response.ok) return;
            const page = new DOMParser().parseFromString(await response.text(), "text/html");
            const metrics = page.querySelector(".watch-metrics");
            if (metrics && !signal.aborted) artistMetrics.replaceChildren(metrics);
        }).catch(() => {});
    }
    const lookup = document.querySelector("[data-direct-lookup]");
    if (lookup) {
        const status = document.querySelector("[data-direct-looking]");
        const outlet = lookup.closest("[data-app-view]");
        const observer = new MutationObserver(() => {
            const pending = outlet.hasAttribute("aria-busy");
            status.hidden = !pending;
            lookup.querySelector("button[type=submit]").disabled = pending;
        });
        observer.observe(outlet, { attributes: true, attributeFilter: ["aria-busy"] });
        signal.addEventListener("abort", () => observer.disconnect(), { once: true });
    }

    listen(document, "submit", event => {
        const form = event.target;
        if (!form.matches("[data-edit-watch]")) return;
        const dialog = document.getElementById(form.dataset.editWatch);
        if (typeof dialog?.showModal !== "function") return;
        event.preventDefault();
        dialog.showModal();
    });

    for (const fields of document.querySelectorAll("[data-watch-interval-fields]")) {
        const interval = fields.querySelector('[name="interval"]');
        const custom = fields.querySelector("[data-custom-interval]");
        const value = custom.querySelector('[name="custom_interval"]');
        const unit = custom.querySelector('[name="interval_unit"]');
        const maxMinutes = Number(value.max);

        function updateInterval() {
            const isCustom = interval.value === "custom";
            value.disabled = unit.disabled = !isCustom;
            value.required = isCustom;
            value.max = unit.value === "hours" ? Math.floor(maxMinutes / 60) : maxMinutes;
        }

        interval.addEventListener("change", updateInterval);
        unit.addEventListener("change", updateInterval);
        updateInterval();
    }

    const watchList = document.querySelector("[data-watch-list]");
    if (watchList) {
        const rows = new Map(Array.from(watchList.querySelectorAll("[data-watch-id]"), row => [
            row.dataset.watchId,
            {
                title: row.querySelector("[data-watch-title]"),
                alias: row.querySelector("[data-watch-alias]"),
                counts: row.querySelector("[data-watch-counts]"),
                interval: row.querySelector("[data-watch-interval]"),
                badge: row.querySelector("[data-watch-status] .ak-badge"),
                error: row.querySelector("[data-watch-error]"),
                edit: row.querySelector("[data-edit-watch] button"),
            },
        ]));
        let refreshing = false;

        function updateText(element, value) {
            if (element.textContent !== value) element.textContent = value;
        }

        async function refreshStatus() {
            if (refreshing || document.hidden || rows.size === 0) return;
            refreshing = true;
            const controller = new AbortController();
            const timeout = setTimeout(() => controller.abort(), 5000);
            try {
                const query = new URLSearchParams({ after: watchList.dataset.watchList });
                const response = await fetch(`/watch-status?${query}`, { signal: controller.signal });
                if (!response.ok) return;
                for (const watch of await response.json()) {
                    const row = rows.get(String(watch.id));
                    if (!row) continue;
                    updateText(row.title, watch.name);
                    row.edit.setAttribute("aria-label", `Edit ${watch.name}`);
                    updateText(row.alias, watch.alias);
                    updateText(row.counts, watch.counts);
                    updateText(row.interval, watch.interval);
                    row.alias.hidden = !watch.alias;
                    row.badge.dataset.tone = watch.tone;
                    updateText(row.badge, watch.status);
                    updateText(row.error.firstElementChild, watch.error ?? "");
                    row.error.hidden = !watch.error;
                }
            } catch {
                // The next poll will retry; keep the last known status visible.
            } finally {
                clearTimeout(timeout);
                refreshing = false;
            }
        }

        setInterval(refreshStatus, 3000);
        listen(document, "visibilitychange", refreshStatus);
    }

    const themeForm = document.querySelector("[data-theme-form]");
    if (themeForm) {
        const schemes = JSON.parse(themeForm.dataset.themeForm);
        const scope = document.querySelector(".app[data-ak-theme]");
        const meta = document.querySelector('meta[name="color-scheme"]');
        const error = themeForm.querySelector("[data-theme-error]");
        let save = Promise.resolve();

        themeForm.addEventListener("change", event => {
            const control = event.target;
            if (control.name !== "theme" || !control.checked || !Object.hasOwn(schemes, control.value)) return;
            const theme = control.value;
            scope.dataset.akTheme = theme;
            meta.content = schemes[theme];
            error.hidden = true;

            // Serialize cookie updates so the most recent selection remains saved.
            save = save.then(async () => {
                if (scope.dataset.akTheme !== theme) return;
                try {
                    const response = await fetch(themeForm.action, {
                        method: "POST",
                        keepalive: true,
                        headers: { Accept: "application/json" },
                        body: new URLSearchParams({ theme }),
                    });
                    if (!response.ok) throw new Error("Theme save failed");
                } catch {
                    if (scope.dataset.akTheme === theme) error.hidden = false;
                }
            });
        });
    }

    const releaseCarousel = document.querySelector("[data-release-carousel]");
    if (releaseCarousel) {
        const shelf = releaseCarousel.querySelector(".release-shelf");
        const controls = releaseCarousel.querySelector("[data-release-controls]");
        const [previous, next] = controls.querySelectorAll("button");
        const status = releaseCarousel.querySelector("[data-release-status]");
        const cards = Array.from(shelf.children);
        let pendingOffset;
        let settledIndex = 0;

        const end = () => Math.max(0, shelf.scrollWidth - shelf.clientWidth);
        const step = () => cards.length > 1
            ? cards[1].getBoundingClientRect().left - cards[0].getBoundingClientRect().left
            : shelf.clientWidth;

        function updateControls() {
            const maxOffset = end();
            controls.hidden = maxOffset <= 1;
            previous.setAttribute("aria-disabled", String(shelf.scrollLeft <= 1));
            next.setAttribute("aria-disabled", String(maxOffset - shelf.scrollLeft <= 1));
        }

        function scrollReleases(direction, button) {
            if (button.getAttribute("aria-disabled") === "true") return;
            const cardWidth = step();
            const card = cards[0].getBoundingClientRect();
            const track = shelf.getBoundingClientRect();
            const inset = card.left - track.left + shelf.scrollLeft;
            const visibleCards = Math.max(1, 1 + Math.floor((track.width - 2 * inset - card.width + 1) / cardWidth));
            const offset = pendingOffset ?? shelf.scrollLeft;
            pendingOffset = Math.max(0, Math.min(end(), offset + direction * visibleCards * cardWidth));
            shelf.scrollTo({ left: pendingOffset });
        }

        function settle() {
            pendingOffset = undefined;
            updateControls();
            const index = Math.floor((shelf.scrollLeft + 1) / step());
            if (index !== settledIndex) {
                settledIndex = index;
                status.textContent = `Release ${index + 1} of ${cards.length}`;
            }
        }

        previous.addEventListener("click", () => scrollReleases(-1, previous));
        next.addEventListener("click", () => scrollReleases(1, next));
        if ("onscrollend" in shelf) {
            shelf.addEventListener("scrollend", settle);
        } else {
            let timer;
            shelf.addEventListener("scroll", () => {
                clearTimeout(timer);
                timer = setTimeout(settle, 120);
            }, { passive: true });
        }
        releaseCarousel.dataset.enhanced = "";
        updateControls();
        new ResizeObserver(updateControls).observe(shelf);
    }

    const trackList = document.querySelector("[data-track-list]");
    if (trackList) {
        const downloadAll = document.querySelector(".watch-download-all");
        const releaseCards = Array.from(trackList.querySelectorAll("[data-release-track-ids]"), link => ({
            link,
            ids: link.dataset.releaseTrackIds.split(" ").map(Number),
        }));
        const rows = new Map();
        for (const row of trackList.querySelectorAll("[data-track-id]")) {
            const id = Number(row.dataset.trackId);
            if (!rows.has(id)) rows.set(id, []);
            rows.get(id).push({
                catalog: row.dataset.trackCatalog,
                badge: row.querySelector(".ak-badge"),
                play: row.querySelector("[data-play-track]"),
                download: row.querySelector(".track-download"),
                error: row.querySelector(".track-error"),
            });
        }
        let refreshing = false;

        async function refreshTracks() {
            if (refreshing || document.hidden) return;
            refreshing = true;
            try {
                const response = await fetch(trackList.dataset.trackList, { signal: AbortSignal.timeout(5000) });
                if (!response.ok) return;
                const tracks = await response.json();
                if (tracks.length !== rows.size || tracks.some(track => rows.get(track.id)?.[0].catalog !== track.catalog)) {
                    // Refresh release groups without interrupting an open player.
                    if (!document.querySelector("[data-audio-player]:not([hidden])")) {
                        window.dispatchEvent(new Event("audio-audit:refresh-view"));
                        return;
                    }
                }
                downloadAll.disabled = !tracks.some(track => track.downloadable);
                for (const track of tracks) {
                    for (const row of rows.get(track.id) ?? []) {
                        if (row.badge.textContent !== track.label) row.badge.textContent = track.label;
                        row.badge.dataset.tone = track.tone;
                        setTrackPlayback(row.play, track);
                        row.download.hidden = !track.downloadable;
                        row.error.hidden = !track.error;
                        const error = row.error.firstElementChild;
                        if (error.textContent !== (track.error ?? "")) error.textContent = track.error ?? "";
                    }
                }
                if (releaseCards.length) {
                    const playable = new Map(tracks.filter(track => track.playback).map(track => [track.id, track]));
                    for (const { link, ids } of releaseCards) {
                        const track = ids.map(id => playable.get(id)).find(Boolean);
                        if (!track) {
                            link.removeAttribute("href");
                            link.removeAttribute("aria-label");
                            link.setAttribute("aria-disabled", "true");
                        } else if (link.getAttribute("href") !== track.playback) {
                            const source = rows.get(track.id)?.[0].play;
                            if (!source) continue;
                            link.setAttribute("href", track.playback);
                            link.removeAttribute("aria-disabled");
                            link.setAttribute("aria-label", source.getAttribute("aria-label"));
                            link.dataset.title = source.dataset.title;
                            link.dataset.artist = source.dataset.artist;
                            link.dataset.mime = track.mime ?? "";
                            setPlaybackArtwork(link.querySelector(".track-thumbnail"), track.playback);
                        }
                    }
                }
            } catch {
                // Keep the last known state visible until the next poll succeeds.
            } finally {
                refreshing = false;
            }
        }

        setInterval(refreshTracks, 3000);
        listen(document, "visibilitychange", refreshTracks);
    }

    const libraryStats = document.querySelector("[data-library-stats]");
    if (libraryStats) {
        const stats = libraryStats;
        const note = document.querySelector("[data-library-note]");
        const formatNumber = new Intl.NumberFormat("en", { useGrouping: true });
        const n = value => formatNumber.format(value);

        async function loadOverview() {
            stats.setAttribute("aria-busy", "true");
            try {
                const response = await fetch("/library/overview", { signal: AbortSignal.timeout(60000) });
                if (!response.ok) throw new Error("Could not read library totals.");
                const totals = await response.json();
                for (const count of stats.querySelectorAll("[data-library-count]")) {
                    const counter = count.querySelector("[data-ak-counter]");
                    const value = totals[count.dataset.libraryCount];
                    if (counter.dataset.value === String(value)) continue;
                    const text = n(value);
                    counter.dataset.value = String(value);
                    counter.dataset.number = text;
                    counter.querySelector(".ak-visually-hidden").textContent = text;
                    counter.querySelector("[data-ak-counter-static]").textContent = text;
                }
                note.textContent = totals.unreadable ? `${n(totals.unreadable)} files or folders could not be read.` : "";
            } catch {
                note.textContent = "Could not load library totals. Reload the page to retry.";
            } finally {
                note.hidden = !note.textContent;
                stats.setAttribute("aria-busy", "false");
            }
        }

        listen(window, "pageshow", event => { if (event.persisted) void loadOverview(); });
        if (stats.hasAttribute("data-overview-failed")) void loadOverview();
    }

    function setTrackPlayback(link, track) {
        if (link.getAttribute("href") === track.playback) return;
        if (!track.playback) {
            link.removeAttribute("href");
            link.hidden = true;
            return;
        }
        link.setAttribute("href", track.playback);
        link.dataset.mime = track.mime ?? "";
        link.hidden = false;
        setPlaybackArtwork(link.parentElement, track.playback);
    }

    function setPlaybackArtwork(cover, playback) {
        const src = playback.replace("/library/audio/", "/library/artwork/");
        const artwork = cover.querySelector("[data-song-artwork]");
        if (artwork) {
            if (!artwork.hasAttribute("data-local-artwork")) artwork.dataset.artworkFallback = src;
            else if (artwork.getAttribute("src") !== src) {
                artwork.hidden = false;
                artwork.src = src;
            }
        } else {
            const img = document.createElement("img");
            img.dataset.songArtwork = "";
            img.dataset.localArtwork = "";
            img.alt = "";
            img.width = img.height = 80;
            img.loading = "lazy";
            img.src = src;
            cover.prepend(img);
        }
    }

    function whenVisible(element, reveal) {
        if (!("IntersectionObserver" in window)) {
            reveal();
            return;
        }
        const observer = new IntersectionObserver(entries => {
            if (!entries.some(entry => entry.isIntersecting)) return;
            observer.disconnect();
            reveal();
        });
        observer.observe(element);
        signal.addEventListener("abort", () => observer.disconnect(), { once: true });
    }

    const storageTotals = document.querySelector(".library-storage-totals");
    if (storageTotals) {
        whenVisible(storageTotals, () => {
            for (const template of storageTotals.querySelectorAll("[data-storage-counter] template")) {
                template.parentElement.replaceChildren(template.content);
            }
            storageTotals.setAttribute("data-storage-animated", "");
        });
    }

    const watchGrid = document.querySelector("#library-watch-grid");
    if (watchGrid) {
        const more = document.querySelector("[data-library-watch-more]");
        const button = more.querySelector("button");
        const cards = Array.from(watchGrid.children);
        const batchRows = 4;
        const motion = matchMedia("(prefers-reduced-motion: no-preference)");
        let columns = 1;
        let shown = cards.length;
        let requested = 0;

        function renderWatches() {
            columns = getComputedStyle(watchGrid).gridTemplateColumns.split(" ").length;
            const focused = document.activeElement.closest("#library-watch-grid > li");
            const minimum = Math.max(requested, cards.indexOf(focused) + 1);
            const rows = Math.max(batchRows, Math.ceil(minimum / columns));
            const limit = Math.min(rows * columns, cards.length);
            for (let index = Math.min(shown, limit); index < Math.max(shown, limit); index++) {
                cards[index].hidden = index >= limit;
            }
            shown = limit;
            more.hidden = shown === cards.length;
        }

        function staggerWatches(start) {
            if (!motion.matches) return;
            for (let index = start; index < shown; index++) {
                const card = cards[index];
                if (card.contains(document.activeElement)) continue;
                const offset = index - start;
                const wave = Math.floor(offset / columns) + offset % columns;
                card.animate(
                    [{ opacity: 0, transform: "translateY(.5rem)" }, { opacity: 1, transform: "none" }],
                    { duration: 280, delay: wave * 38, easing: "ease-out", fill: "backwards" },
                );
            }
        }

        renderWatches();
        const resize = new ResizeObserver(renderWatches);
        resize.observe(watchGrid);
        button.addEventListener("click", event => {
            const previous = shown;
            requested = shown + batchRows * columns;
            renderWatches();
            if (event.detail === 0 || more.hidden) cards[previous]?.querySelector("a")?.focus();
            staggerWatches(previous);
        });
    }

    const storageRange = document.querySelector("[data-storage-range]");
    if (storageRange) {
        const historyPanel = document.querySelector("[data-storage-history]");
        const status = document.querySelector("[data-storage-status]");
        const apply = storageRange.querySelector("[data-storage-apply]");
        let pending;
        storageRange.addEventListener("change", async event => {
            if (event.target.name !== "days") return;
            const days = event.target.value;
            pending?.abort();
            const request = new AbortController();
            pending = request;
            historyPanel.setAttribute("aria-busy", "true");
            status.textContent = "";
            status.classList.add("ak-visually-hidden");
            try {
                const url = new URL("/library/usage/history", location.origin);
                url.searchParams.set("days", days);
                const response = await fetch(url, {
                    signal: AbortSignal.any([request.signal, AbortSignal.timeout(30000)]),
                });
                if (!response.ok) throw new Error("Could not load storage history");
                const documentFragment = new DOMParser().parseFromString(await response.text(), "text/html");
                const chart = documentFragment.body.firstElementChild;
                if (!chart?.hasAttribute("data-storage-chart") || chart.dataset.days !== days) {
                    throw new Error("Unexpected storage history response");
                }
                if (pending !== request) return;
                const current = historyPanel.firstElementChild;
                if (updateChart(current?.querySelector("figure"), chart.querySelector("figure"))) {
                    current.dataset.days = days;
                } else {
                    historyPanel.replaceChildren(chart);
                }
                const page = new URL(location.href);
                page.searchParams.set("days", days);
                history.replaceState(history.state, "", page);
                apply.removeAttribute("data-storage-retry");
                status.textContent = `Showing ${days} days of storage history.`;
            } catch {
                if (pending !== request) return;
                apply.setAttribute("data-storage-retry", "");
                status.classList.remove("ak-visually-hidden");
                status.textContent = "Could not load this range. Use Apply range to retry.";
            } finally {
                if (pending === request) {
                    pending = undefined;
                    historyPanel.removeAttribute("aria-busy");
                }
            }
        });
    }

    const doctor = document.querySelector("[data-library-doctor]");
    if (doctor) {
        const element = name => doctor.querySelector(`[data-${name}]`);
        const scope = element("doctor-scope");
        const watch = doctor.dataset.doctorWatch;
        const config = element("doctor-config");
        const fields = config.querySelector("fieldset");
        const confirm = element("doctor-confirm");
        const optimize = confirm.querySelector("button");
        const quarantine = element("doctor-quarantine");
        const duplicateScroll = element("doctor-duplicate-scroll");
        const duplicateStatus = element("doctor-duplicate-status");
        const cleanup = element("doctor-cleanup");
        const cleanupDialog = element("doctor-cleanup-dialog");
        const cleanupStatus = element("doctor-cleanup-status");
        const cleanupList = element("doctor-cleanup-list");
        const cleanupDelete = cleanupDialog.querySelector(".doctor-cleanup-delete");
        const cleanupClose = cleanupDialog.querySelector(".doctor-cleanup-close");
        let cleanupPreview;
        let deleting = false;
        const alert = element("doctor-error");
        const job = element("doctor-job");
        const progress = element("doctor-progress");
        const updateProgress = progressRenderer(progress.querySelector("[data-task-progress]"));
        const formatNumber = new Intl.NumberFormat();
        const n = value => formatNumber.format(value);
        const phaseLabels = {
            queued_analysis: watch ? "Waiting to analyze downloaded songs" : "Waiting to analyze the library",
            analyzing: watch ? "Analyzing downloaded songs" : "Analyzing library",
            review: "Review analysis",
            queued_optimization: watch ? "Waiting to optimize downloaded songs" : "Waiting to optimize the library",
            optimizing: watch ? "Optimizing downloaded songs" : "Optimizing library",
            complete: "Doctor finished",
            failed: "Doctor stopped",
            cancelled: "Doctor stopped",
        };
        const active = new Set(["queued_analysis", "analyzing", "queued_optimization", "optimizing"]);
        const labels = {
            moves: "to move",
            conversions: "to convert",
            covers: "cover lookups",
            lyrics: "lyric lookups",
            duplicates: "duplicates to quarantine",
        };
        let state;
        let submitting = false;
        let refreshing = false;
        let timer;
        let revision = 0;
        let editedPlan;
        let previewJob;
        let previewRequest;

        function endpoint(action = "") {
            const url = new URL(`/library/doctor${action}`, window.location.origin);
            if (watch) url.searchParams.set("watch", watch);
            return url;
        }

        function showError(message) {
            alert.querySelector("span").textContent = message;
            alert.hidden = !message;
        }

        function updateFields() {
            const allowed = !["flac", "keep"].includes(config.elements.format.value);
            const bitrate = config.elements.bitrate;
            bitrate.disabled = !allowed;
            if (!allowed) bitrate.value = "";
            config.elements.layout.disabled = !config.elements.sort.checked;
        }

        async function loadDuplicates(id) {
            const request = {};
            previewRequest = request;
            duplicateStatus.textContent = "Loading files to quarantine…";
            duplicateStatus.hidden = false;
            const url = endpoint("/duplicates");
            url.searchParams.set("id", id);
            try {
                const response = await fetch(url, { signal: AbortSignal.timeout(10000) });
                if (!response.ok) throw new Error("Could not load files to quarantine.");
                const paths = await response.json();
                if (previewRequest !== request) return;
                const items = document.createDocumentFragment();
                for (const path of paths) {
                    const item = document.createElement("li");
                    item.textContent = path;
                    items.append(item);
                }
                element("doctor-duplicates").replaceChildren(items);
                duplicateScroll.scrollTop = 0;
                previewJob = id;
                duplicateStatus.hidden = true;
                duplicateScroll.hidden = false;
                optimize.disabled = submitting;
            } catch {
                if (previewRequest === request) duplicateStatus.textContent = "Could not load files to quarantine. Retrying…";
            } finally {
                if (previewRequest === request) previewRequest = undefined;
            }
        }

        async function loadQuarantine(id, notice = "") {
            const preview = { id };
            cleanupPreview = preview;
            cleanupList.hidden = true;
            cleanupDelete.disabled = true;
            cleanupStatus.textContent = "Loading quarantined songs…";
            const url = endpoint("/quarantine");
            url.searchParams.set("id", id);
            try {
                const response = await fetch(url, { signal: AbortSignal.timeout(10000) });
                if (!response.ok) throw new Error("Could not load quarantined songs.");
                const songs = await response.json();
                if (cleanupPreview !== preview || !cleanupDialog.open) return;
                const items = document.createDocumentFragment();
                for (const song of songs) {
                    const item = document.createElement("li");
                    const files = document.createElement("dl");
                    for (const [label, paths] of [["Delete", song.delete], ["Keep", [song.keep]]]) {
                        const term = document.createElement("dt");
                        term.textContent = label;
                        files.append(term);
                        for (const path of paths) {
                            const value = document.createElement("dd");
                            value.textContent = path;
                            files.append(value);
                        }
                    }
                    item.append(files);
                    items.append(item);
                }
                cleanupList.replaceChildren(items);
                cleanupList.hidden = !songs.length;
                cleanupStatus.textContent = notice || (songs.length ?
                    `${n(songs.length)} quarantined ${songs.length === 1 ? "song" : "songs"}` :
                    "There are no quarantined songs left in this run.");
                cleanupDelete.disabled = !songs.length || state?.id !== id;
            } catch {
                if (cleanupPreview === preview && cleanupDialog.open) {
                    cleanupStatus.textContent = "Could not load quarantined songs. Close and reopen the review to retry.";
                }
            }
        }

        function render(next) {
            const phaseChanged = state?.phase !== next.phase || state?.id !== next.id || state?.stopping !== next.stopping;
            if (state?.id !== next.id && next.options) {
                const options = next.options;
                config.elements.format.value = options.format;
                config.elements.bitrate.value = options.bitrate ?? "";
                config.elements.sort.checked = options.layout !== null;
                if (options.layout !== null) config.elements.layout.value = options.layout;
                for (const field of ["cover", "lyrics", "deduplicate"]) {
                    config.elements[field].checked = options[field];
                }
                updateFields();
            }
            state = next;
            cleanup.hidden = !next.quarantined || !["complete", "cancelled"].includes(next.phase);
            if (!deleting && cleanupDialog.open && cleanupPreview?.id !== next.id) cleanupDialog.close();
            const deleted = element("doctor-deleted");
            deleted.hidden = !next.deleted;
            if (next.deleted) {
                const summary = `${n(next.deleted)} quarantined ${next.deleted === 1 ? "song" : "songs"} deleted.`;
                if (deleted.textContent !== summary) deleted.textContent = summary;
            }
            fields.disabled = submitting || active.has(next.phase);
            const stale = editedPlan === next.id && next.phase === "review";
            element("doctor-stale").hidden = !stale;
            confirm.hidden = next.phase !== "review" || stale;
            quarantine.hidden = confirm.hidden || !next.duplicates;
            const needsPreview = !quarantine.hidden && previewJob !== next.id;
            optimize.disabled = submitting || needsPreview;
            if (phaseChanged || quarantine.hidden) {
                previewRequest = undefined;
                duplicateStatus.hidden = true;
                duplicateScroll.hidden = previewJob !== next.id;
            }
            if (needsPreview && !previewRequest) void loadDuplicates(next.id);
            job.hidden = next.phase === "idle";
            if (job.hidden) return;

            if (phaseChanged) element("doctor-phase").textContent = next.stopping ? "Stopping Doctor…" : phaseLabels[next.phase];
            const analyzing = ["queued_analysis", "analyzing"].includes(next.phase);
            progress.hidden = !active.has(next.phase);
            if (progress.hidden) updateProgress(null, 100, "", false);
            if (!progress.hidden) {
                const checking = analyzing && next.duplicate_candidates > 0;
                const total = checking ? next.duplicate_candidates : analyzing ? next.songs : next.planned;
                const count = checking ? next.fingerprinted : analyzing ? next.analyzed : next.processed;
                const progressLabel = checking ? "checked for duplicates" : analyzing ? "analyzed" : "processed";
                updateProgress(total ? count : null, total, analyzing ? "Analysis progress" : "Optimization progress");
                element("doctor-progress-caption").textContent = total ?
                    `${n(count)} of ${n(total)} songs ${progressLabel}` :
                    (next.phase.startsWith("queued") ? "Waiting for the music worker…" : "Finding songs…");
            }

            const summary = element("doctor-summary");
            summary.hidden = analyzing || next.phase === "failed";
            if (!summary.hidden) {
                for (const count of summary.querySelectorAll("[data-doctor-count]")) {
                    count.textContent = n(next[count.dataset.doctorCount]);
                }
            }
            const breakdown = element("doctor-breakdown");
            breakdown.textContent = Object.entries(labels).filter(([key]) => next[key])
                .map(([key, label]) => `${n(next[key])} ${label}`).join(" · ");
            breakdown.hidden = summary.hidden || !breakdown.textContent;
            const missing = element("doctor-missing");
            missing.hidden = summary.hidden || !next.missing_tags;
            missing.textContent = `${n(next.missing_tags)} ${next.missing_tags === 1 ? "song lacks" : "songs lack"} metadata needed for some selected repairs.`;
            const deferred = element("doctor-deferred");
            deferred.hidden = summary.hidden || !next.deferred_sidecars;
            if (next.deferred_sidecars) {
                deferred.textContent = `Artwork or lyrics lookup is deferred for ${n(next.deferred_sidecars)} ${next.deferred_sidecars === 1 ? "song" : "songs"}. Run Doctor again later to retry.`;
            }

            const result = element("doctor-result");
            result.hidden = !["complete", "cancelled"].includes(next.phase);
            if (phaseChanged && !result.hidden) {
                result.textContent = next.phase === "cancelled" ?
                    (next.processed ? `Stopped after ${n(next.processed)} of ${n(next.planned)} songs were processed. ${n(next.changed)} changed.` : "No changes were applied.") :
                    next.planned ?
                    `${n(next.processed)} processed · ${n(next.changed)} changed${next.unresolved ? ` · ${n(next.unresolved)} still missing artwork or lyrics` : ""}` :
                    "No changes are ready to apply.";
            }
            element("doctor-issues").hidden = !next.errors;
            if (next.errors) {
                element("doctor-issue-count").textContent = `${n(next.errors)} ${next.errors === 1 ? "issue" : "issues"}`;
                const list = element("doctor-messages");
                if (list.dataset.count !== String(next.errors)) {
                    list.replaceChildren(...next.messages.map(message => {
                        const item = document.createElement("li");
                        item.textContent = message;
                        return item;
                    }));
                    list.dataset.count = next.errors;
                }
            }
        }

        function schedule(delay) {
            clearTimeout(timer);
            timer = setTimeout(refresh, delay);
        }

        async function refresh() {
            if (submitting || deleting || refreshing || document.hidden) return;
            refreshing = true;
            const requestedRevision = revision;
            try {
                const response = await fetch(endpoint(), { signal: AbortSignal.timeout(5000) });
                if (!response.ok) throw new Error("Could not load Doctor status.");
                const status = await response.json();
                if (!submitting && !deleting && revision === requestedRevision) {
                    if (!state) showError("");
                    render(status);
                }
            } catch {
                if (!state) showError("Could not load Doctor status. Retrying…");
            } finally {
                refreshing = false;
                schedule(active.has(state?.phase) ? 600 : 2500);
            }
        }

        async function submit(url, data) {
            submitting = true;
            revision++;
            if (state) render(state);
            showError("");
            try {
                const response = await fetch(url, {
                    method: "POST",
                    headers: { "Content-Type": "application/json" },
                    body: JSON.stringify(data),
                    keepalive: true,
                    signal: AbortSignal.timeout(10000),
                });
                if (!response.ok) throw new Error(await response.text());
                render(await response.json());
                window.dispatchEvent(new Event("doctor-runs-changed"));
            } catch (error) {
                showError(error.message || "Could not start Doctor.");
            } finally {
                submitting = false;
                if (state) render(state);
                schedule(100);
            }
        }

        scope.addEventListener("change", () => scope.form.requestSubmit());
        config.addEventListener("input", () => {
            if (state?.phase === "review") {
                editedPlan = state.id;
                render(state);
            }
            updateFields();
        });
        config.addEventListener("submit", event => {
            event.preventDefault();
            const data = new FormData(config);
            void submit(endpoint(), {
                format: data.get("format"),
                bitrate: data.get("bitrate") || "",
                layout: data.get("layout") || "",
                sort: data.has("sort"),
                cover: data.has("cover"),
                lyrics: data.has("lyrics"),
                deduplicate: data.has("deduplicate"),
            });
        });
        confirm.addEventListener("submit", event => {
            event.preventDefault();
            if (!confirm.hidden && !optimize.disabled) void submit(endpoint("/optimize"), { id: state.id });
        });
        cleanup.querySelector("button").addEventListener("click", () => {
            if (cleanup.hidden || cleanupDialog.open) return;
            cleanupDialog.showModal();
            cleanupClose.focus();
            void loadQuarantine(state.id);
        });
        cleanupClose.addEventListener("click", () => cleanupDialog.close());
        cleanupDialog.addEventListener("cancel", event => { if (deleting) event.preventDefault(); });
        element("doctor-cleanup-form").addEventListener("submit", async event => {
            event.preventDefault();
            if (cleanupDelete.disabled || deleting || cleanupPreview?.id !== state?.id) return;
            deleting = true;
            revision++;
            cleanupDelete.disabled = true;
            cleanupClose.disabled = true;
            cleanupStatus.textContent = "Deleting quarantined files…";
            const id = state.id;
            try {
                const response = await fetch(endpoint("/quarantine"), {
                    method: "POST",
                    headers: { "Content-Type": "application/json" },
                    body: JSON.stringify({ id }),
                });
                if (!response.ok) throw new Error(await response.text());
                const result = await response.json();
                render(result);
                if (result.quarantined) {
                    await loadQuarantine(id, "Some songs could not be deleted. See the Doctor issues below the result for details.");
                } else {
                    cleanupDialog.close();
                    element("doctor-deleted").focus();
                }
            } catch (error) {
                await loadQuarantine(id, error.message || "Could not delete quarantined songs.");
            } finally {
                deleting = false;
                cleanupClose.disabled = false;
                schedule(100);
            }
        });
        listen(document, "visibilitychange", () => { if (!document.hidden) schedule(0); });
        listen(window, "pageshow", event => { if (event.persisted) schedule(0); });
        listen(window, "doctor-runs-changed", () => schedule(0));
        updateFields();
        void refresh();
    }

    const doctorRuns = document.querySelector("[data-doctor-runs]");
    if (doctorRuns) {
        const list = doctorRuns.querySelector("[data-doctor-run-list]");
        const template = doctorRuns.querySelector("[data-doctor-run-template]");
        const empty = doctorRuns.querySelector("[data-doctor-runs-empty]");
        const message = doctorRuns.querySelector("[data-doctor-runs-message]");
        const resume = document.querySelector("[data-doctor-resume]");
        const rows = new Map();
        const formatNumber = new Intl.NumberFormat();

        function scopeHref(watch) {
            return `/doctor?scope=${watch ?? "all"}`;
        }

        function showMessage(text) {
            message.textContent = text;
            message.hidden = !text;
        }

        function setArmed(row, armed) {
            clearTimeout(row.timeout);
            row.deadline = armed ? performance.now() + 5000 : 0;
            row.button.toggleAttribute("data-armed", armed);
            row.button.setAttribute("aria-label", `${armed ? "Confirm stop" : "Stop Doctor run"} for ${row.name}`);
            if (armed) row.timeout = setTimeout(() => setArmed(row, false), 5000);
        }

        function render(runs) {
            if (resume) {
                const latest = runs.find(run => run.latest);
                const selected = doctor?.dataset.doctorWatch ?? "all";
                resume.hidden = !latest || String(latest.watch ?? "all") === selected;
                if (!resume.hidden) resume.querySelector("a").href = scopeHref(latest.watch);
            }

            const ids = new Set(runs.map(run => run.id));
            for (const [id, row] of rows) {
                if (ids.has(id)) continue;
                clearTimeout(row.timeout);
                row.element.remove();
                rows.delete(id);
            }
            let next = list.firstElementChild;
            for (const run of runs) {
                let row = rows.get(run.id);
                if (!row) {
                    const element = template.content.firstElementChild.cloneNode(true);
                    const button = element.querySelector("button");
                    row = { element, button, name: run.name, deadline: 0, requesting: false, stopRequested: false };
                    const link = element.querySelector("a");
                    link.href = scopeHref(run.watch);
                    link.textContent = run.name;
                    setArmed(row, false);
                    button.addEventListener("click", () => {
                        if (row.requesting || row.stopRequested || button.disabled) return;
                        if (performance.now() < row.deadline) void stop(run.id, row);
                        else setArmed(row, true);
                    });
                    rows.set(run.id, row);
                }
                if (row.element !== next) list.insertBefore(row.element, next);
                next = row.element.nextElementSibling;
                const stopping = row.stopRequested || run.stopping;
                const phase = row.element.querySelector("[data-doctor-run-phase]");
                const label = stopping ? "Stopping…" : doctorPhases[run.phase];
                if (phase.textContent !== label) phase.textContent = label;
                phase.parentElement.dataset.tone = stopping || run.phase === "review" ? "warning" : "info";
                const count = row.element.querySelector("[data-doctor-run-count]");
                count.textContent = run.total ? (run.phase === "review" ?
                    `${formatNumber.format(run.total)} ready to process` :
                    `${formatNumber.format(run.count)} of ${formatNumber.format(run.total)} songs`) : "";
                row.button.disabled = stopping || row.requesting;
                if (row.button.disabled && row.deadline) setArmed(row, false);
            }
            empty.hidden = runs.length !== 0;
        }

        async function stop(id, row) {
            row.requesting = true;
            row.button.disabled = true;
            setArmed(row, false);
            showMessage("");
            try {
                const response = await fetch(`/doctor/runs/${id}/stop`, {
                    method: "POST", keepalive: true, signal: AbortSignal.timeout(5000),
                });
                if (response.status === 404) return;
                if (!response.ok) throw new Error("Could not stop the Doctor run.");
                row.stopRequested = true;
            } catch {
                showMessage("Could not stop the Doctor run. Try again.");
            } finally {
                row.requesting = false;
                row.button.disabled = row.stopRequested;
                window.dispatchEvent(new Event("doctor-runs-changed"));
            }
        }

        listen(window, "doctor-runs-updated", () => render(latestDoctorRuns));
        listen(window, "pagehide", () => {
            for (const row of rows.values()) setArmed(row, false);
        });
        if (latestDoctorRuns) render(latestDoctorRuns);
    }
}

function progressRenderer(root) {
    const bar = root.querySelector(".task-progress-bar progress");
    const fill = root.querySelector(".ak-progress-fill");
    const spinner = root.querySelector(".task-progress-spinner");
    const ring = root.querySelector(".task-progress-ring");
    const ringProgress = ring?.querySelector("progress");
    const caption = ring?.querySelector("[data-task-percent]");

    return (value, max, label, visible = true) => {
        const unknown = value == null;
        spinner.toggleAttribute("data-ak-spinner-paused", !visible || !unknown);
        if (!visible) return;
        root.toggleAttribute("data-indeterminate", unknown);
        if (unknown) {
            spinner.querySelector("progress").setAttribute("aria-label", label);
            return;
        }
        max = Math.max(1, max);
        value = Math.max(0, Math.min(max, value));
        const percent = value / max * 100;
        bar.max = max;
        bar.value = value;
        bar.setAttribute("aria-label", label);
        fill.style.setProperty("--ak-progress-value", `${percent}%`);
        if (ringProgress) {
            ringProgress.max = max;
            ringProgress.value = value;
            ringProgress.setAttribute("aria-label", label);
            ring.style.setProperty("--task-ring-value", percent);
            const text = `${Math.round(percent)}%`;
            ringProgress.setAttribute("aria-valuetext", text);
            if (caption.textContent !== text) caption.textContent = text;
        }
    };
}

function taskRenderer(panel) {
    const list = panel.querySelector("ul");
    const template = panel.querySelector("template");
    const empty = panel.querySelector("[data-tasks-empty]");
    const scope = panel.dataset.taskList;
    const rows = new Map();
    return tasks => {
        const ids = new Set(tasks.map(task => task.id));
        for (const [id, row] of rows) {
            if (ids.has(id)) continue;
            row.element.remove();
            rows.delete(id);
        }
        let next = list.firstElementChild;
        for (const task of tasks) {
            let row = rows.get(task.id);
            if (!row) {
                const element = template.content.firstElementChild.cloneNode(true);
                row = {
                    element,
                    link: element.querySelector("a"),
                    title: element.querySelector("[data-task-title]"),
                    status: element.querySelector("[data-task-status]"),
                    updateProgress: progressRenderer(element.querySelector("[data-task-progress]")),
                    detail: element.querySelector("[data-task-detail]"),
                    cancel: element.querySelector("[data-task-cancel]"),
                };
                rows.set(task.id, row);
            }
            if (row.element !== next) list.insertBefore(row.element, next);
            next = row.element.nextElementSibling;
            const value = task.progress ?? (task.total > 0 ? Math.min(100, Math.floor((task.done + (task.fraction ?? 0)) / task.total * 100)) : null);
            const percent = value == null ? "" : `${value}%`;
            const name = scope === "sidebar" && task.kind === "download" ? `Download · ${task.title}` : task.title;
            const label = `${name} · ${task.status}`;
            row.element.dataset.taskKind = task.kind;
            row.link.setAttribute("href", task.href);
            row.link.title = percent ? `${label} · ${percent}` : label;
            if (row.title.textContent !== name) row.title.textContent = name;
            if (row.status.textContent !== task.status) row.status.textContent = task.status;
            row.updateProgress(value, 100, `${name} progress`);
            if (scope !== "sidebar") {
                const count = task.total > 0 ? `${task.done} of ${task.total}` : "";
                const detail = [count, task.detail].filter(Boolean).join(" · ");
                if (row.detail.textContent !== detail) row.detail.textContent = detail;
                row.detail.hidden = !detail;
                row.cancel.hidden = task.cancelId == null;
                if (task.cancelId != null) {
                    row.cancel.action = `/direct-download/${task.cancelId}/cancel`;
                    row.cancel.querySelector("button").disabled = task.status === "Cancelling";
                    row.cancel.querySelector("button").setAttribute("aria-label", `Cancel ${task.title}`);
                }
            }
        }
        panel.hidden = scope !== "download" && tasks.length === 0;
        empty.hidden = scope !== "download" || tasks.length > 0;
    };
}

function watchTaskActivity() {
    const renderTasks = taskRenderer(document.querySelector('[data-task-list="sidebar"]'));
    let timer;
    let refreshing = false;
    let revision = 0;

    function schedule(delay) {
        clearTimeout(timer);
        timer = setTimeout(refresh, delay);
    }

    async function refresh() {
        if (document.hidden || refreshing) return;
        refreshing = true;
        const requestedRevision = revision;
        try {
            const response = await fetch("/activity", { signal: AbortSignal.timeout(5000) });
            if (!response.ok) return;
            const activity = await response.json();
            if (revision !== requestedRevision) return;
            latestActivity = activity;
            const runs = activity.doctor;
            latestDoctorRuns = runs;
            const doctor = runs.map(run => ({
                id: `doctor:${run.id}`,
                kind: "doctor",
                title: `Doctor · ${run.name}`,
                href: `/doctor?scope=${run.watch ?? "all"}`,
                status: run.stopping ? "Stopping…" : doctorPhases[run.phase],
                progress: run.phase === "review" ? 100
                    : run.total > 0 ? Math.min(100, Math.round(run.count / run.total * 100)) : null,
            }));
            const downloads = activity.downloads.filter(run => run.cancel_id != null).map(({ task }) => task);
            renderTasks([...doctor, ...downloads, ...(activity.watcher ? [activity.watcher] : [])]);
            window.dispatchEvent(new Event("doctor-runs-updated"));
            window.dispatchEvent(new Event("task-activity-updated"));
        } catch {
            // Keep the latest successful snapshot until the next poll.
        } finally {
            refreshing = false;
            const active = latestActivity?.watcher || latestActivity?.downloads.some(run => run.cancel_id != null)
                || latestDoctorRuns?.some(run => run.phase !== "review");
            schedule(requestedRevision !== revision ? 0 : active ? 1000 : 3000);
        }
    }

    window.addEventListener("doctor-runs-changed", () => {
        revision++;
        schedule(0);
    });
    window.addEventListener("audio-audit:navigated", () => {
        revision++;
        schedule(0);
    });
    document.addEventListener("visibilitychange", () => { if (!document.hidden) schedule(0); });
    window.addEventListener("pageshow", event => { if (event.persisted) schedule(0); });
    void refresh();
}

mountPage();
enableNavigation(mountPage);
watchTaskActivity();
