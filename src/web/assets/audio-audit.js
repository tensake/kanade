document.addEventListener("submit", event => {
    const form = event.target;
    if (!form.matches("[data-edit-watch]")) return;
    const dialog = document.getElementById(form.dataset.editWatch);
    if (typeof dialog?.showModal !== "function") return;
    event.preventDefault();
    dialog.showModal();
});

const watchList = document.querySelector("[data-watch-list]");
if (watchList) {
    const rows = new Map(Array.from(watchList.querySelectorAll("[data-watch-id]"), row => [
        row.dataset.watchId,
        {
            title: row.querySelector("[data-watch-title]"),
            alias: row.querySelector("[data-watch-alias]"),
            counts: row.querySelector("[data-watch-counts]"),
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
    document.addEventListener("visibilitychange", refreshStatus);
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

const trackList = document.querySelector("[data-track-list]");
if (trackList) {
    const downloadAll = document.querySelector(".watch-download-all");
    const rows = new Map(Array.from(trackList.querySelectorAll("[data-track-id]"), row => [
        Number(row.dataset.trackId),
        {
            badge: row.querySelector(".ak-badge"),
            download: row.querySelector(".track-download"),
            error: row.querySelector(".track-error"),
        },
    ]));
    let refreshing = false;

    async function refreshTracks() {
        if (refreshing || document.hidden) return;
        refreshing = true;
        try {
            const response = await fetch(trackList.dataset.trackList, { signal: AbortSignal.timeout(5000) });
            if (!response.ok) return;
            const tracks = await response.json();
            if (tracks.length !== rows.size || tracks.some(track => !rows.has(track.id))) {
                // Reload the album groups when the catalog has changed.
                window.location.reload();
                return;
            }
            downloadAll.disabled = !tracks.some(track => track.downloadable);
            for (const track of tracks) {
                const row = rows.get(track.id);
                if (row.badge.textContent !== track.label) row.badge.textContent = track.label;
                row.badge.dataset.tone = track.tone;
                row.download.hidden = !track.downloadable;
                row.error.hidden = !track.error;
                const error = row.error.firstElementChild;
                if (error.textContent !== (track.error ?? "")) error.textContent = track.error ?? "";
            }
        } catch {
            // Keep the last known state visible until the next poll succeeds.
        } finally {
            refreshing = false;
        }
    }

    setInterval(refreshTracks, 3000);
    document.addEventListener("visibilitychange", refreshTracks);
}

const libraryStats = document.querySelector("[data-library-stats]");
if (libraryStats) {
    const stats = libraryStats;
    const note = document.querySelector("[data-library-note]");
    const counterTemplate = document.querySelector("[data-library-counter]");
    const formatNumber = new Intl.NumberFormat();
    const n = value => formatNumber.format(value);

    async function loadOverview() {
        stats.setAttribute("aria-busy", "true");
        try {
            const response = await fetch("/library/overview", { signal: AbortSignal.timeout(60000) });
            if (!response.ok) throw new Error("Could not read library totals.");
            const totals = await response.json();
            for (const count of stats.querySelectorAll("[data-library-count]")) {
                const existing = count.querySelector("[data-ak-counter]");
                const counter = existing ?? counterTemplate.content.firstElementChild.cloneNode(true);
                const value = totals[count.dataset.libraryCount];
                const text = n(value);
                counter.dataset.value = String(value);
                counter.dataset.number = text;
                counter.querySelector(".ak-visually-hidden").textContent = text;
                counter.querySelector("[data-ak-counter-static]").textContent = text;
                if (!existing) count.replaceChildren(counter);
            }
            note.textContent = totals.unreadable ? `${n(totals.unreadable)} files or folders could not be read.` : "";
        } catch {
            note.textContent = "Could not load library totals. Reload the page to retry.";
        } finally {
            note.hidden = !note.textContent;
            stats.setAttribute("aria-busy", "false");
        }
    }

    window.addEventListener("pageshow", event => { if (event.persisted) void loadOverview(); });
    void loadOverview();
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
    const alert = element("doctor-error");
    const job = element("doctor-job");
    const progress = element("doctor-progress");
    const bar = progress.querySelector("progress");
    const fill = progress.querySelector(".ak-progress-fill");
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
        if (!progress.hidden) {
            const total = analyzing ? next.songs : next.planned;
            const count = analyzing ? next.analyzed : next.processed;
            bar.max = Math.max(1, total);
            if (total) bar.value = count;
            else bar.removeAttribute("value");
            bar.setAttribute("aria-label", analyzing ? "Analysis progress" : "Optimization progress");
            if (!total) fill.style.removeProperty("--ak-progress-value");
            else fill.style.setProperty("--ak-progress-value", `${count / total * 100}%`);
            progress.classList.toggle("doctor-indeterminate", !total);
            element("doctor-progress-caption").textContent = total ?
                `${n(count)} of ${n(total)} songs ${analyzing ? "analyzed" : "processed"}` :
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
        if (submitting || refreshing || document.hidden) return;
        refreshing = true;
        const requestedRevision = revision;
        try {
            const response = await fetch(endpoint(), { signal: AbortSignal.timeout(5000) });
            if (!response.ok) throw new Error("Could not load Doctor status.");
            const status = await response.json();
            if (!submitting && revision === requestedRevision) {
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
    document.addEventListener("visibilitychange", () => { if (!document.hidden) schedule(0); });
    window.addEventListener("pageshow", event => { if (event.persisted) schedule(0); });
    window.addEventListener("doctor-runs-changed", () => schedule(0));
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
    const showReviews = doctorRuns.dataset.doctorRuns === "open";
    const rows = new Map();
    const formatNumber = new Intl.NumberFormat();
    const phases = {
        queued_analysis: "Analysis queued",
        analyzing: "Analyzing",
        review: "Awaiting review",
        queued_optimization: "Optimization queued",
        optimizing: "Optimizing",
    };
    let timer;
    let refreshing = false;
    let revision = 0;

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

        const visible = runs.filter(run => showReviews || run.phase !== "review");
        const ids = new Set(visible.map(run => run.id));
        for (const [id, row] of rows) {
            if (ids.has(id)) continue;
            clearTimeout(row.timeout);
            row.element.remove();
            rows.delete(id);
        }
        let next = list.firstElementChild;
        for (const run of visible) {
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
            const label = stopping ? "Stopping…" : phases[run.phase];
            if (phase.textContent !== label) phase.textContent = label;
            phase.parentElement.dataset.tone = stopping || run.phase === "review" ? "warning" : "info";
            const count = row.element.querySelector("[data-doctor-run-count]");
            count.textContent = run.total ? (run.phase === "review" ?
                `${formatNumber.format(run.total)} ready to process` :
                `${formatNumber.format(run.count)} of ${formatNumber.format(run.total)} songs`) : "";
            row.button.disabled = stopping || row.requesting;
            if (row.button.disabled && row.deadline) setArmed(row, false);
        }
        empty.hidden = visible.length !== 0;
        doctorRuns.hidden = !showReviews && visible.length === 0;
    }

    function schedule(delay) {
        clearTimeout(timer);
        timer = setTimeout(refresh, delay);
    }

    async function refresh() {
        if (document.hidden || refreshing) return;
        refreshing = true;
        const requestedRevision = revision;
        try {
            const response = await fetch("/doctor/runs", { signal: AbortSignal.timeout(5000) });
            if (response.ok) {
                const runs = await response.json();
                if (revision === requestedRevision) render(runs);
            }
        } catch {
            // Keep the latest successful snapshot until the next poll.
        } finally {
            refreshing = false;
            schedule(requestedRevision !== revision ? 0 : rows.size ? 1000 : 3000);
        }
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

    window.addEventListener("doctor-runs-changed", () => {
        revision++;
        schedule(0);
    });
    document.addEventListener("visibilitychange", () => {
        if (!document.hidden) schedule(0);
    });
    window.addEventListener("pagehide", () => {
        for (const row of rows.values()) setArmed(row, false);
    });
    window.addEventListener("pageshow", event => { if (event.persisted) schedule(0); });
    void refresh();
}
