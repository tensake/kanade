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

const library = document.querySelector("[data-library-doctor]");
if (library) {
    const element = name => library.querySelector(`[data-${name}]`);
    const stats = element("library-stats");
    const note = element("library-note");
    const config = element("doctor-config");
    const fields = config.querySelector("fieldset");
    const confirm = element("doctor-confirm");
    const alert = element("doctor-error");
    const job = element("doctor-job");
    const progress = element("doctor-progress");
    const bar = progress.querySelector("progress");
    const fill = progress.querySelector(".ak-progress-fill");
    const formatNumber = new Intl.NumberFormat();
    const n = value => formatNumber.format(value);
    const phaseLabels = {
        queued_analysis: "Waiting to analyze the library",
        analyzing: "Analyzing library",
        review: "Review analysis",
        queued_optimization: "Waiting to optimize the library",
        optimizing: "Optimizing library",
        complete: "Doctor finished",
        failed: "Doctor stopped",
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
    let timer;
    let revision = 0;
    let editedPlan;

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

    async function loadOverview() {
        stats.setAttribute("aria-busy", "true");
        try {
            const response = await fetch("/library/overview", { signal: AbortSignal.timeout(60000) });
            if (!response.ok) throw new Error("Could not read library totals.");
            const totals = await response.json();
            for (const count of stats.querySelectorAll("[data-library-count]")) {
                count.textContent = n(totals[count.dataset.libraryCount]);
            }
            note.textContent = totals.unreadable ? `${n(totals.unreadable)} files or folders could not be read.` : "";
        } catch {
            note.textContent = "Could not load library totals. Reload the page to retry.";
        } finally {
            note.hidden = !note.textContent;
            stats.setAttribute("aria-busy", "false");
        }
    }

    function render(next) {
        const phaseChanged = state?.phase !== next.phase || state?.id !== next.id;
        state = next;
        fields.disabled = submitting || active.has(next.phase);
        const stale = editedPlan === next.id && next.phase === "review";
        element("doctor-stale").hidden = !stale;
        confirm.hidden = next.phase !== "review" || stale;
        confirm.querySelector("button").disabled = submitting;
        job.hidden = next.phase === "idle";
        if (job.hidden) return;

        if (phaseChanged) element("doctor-phase").textContent = phaseLabels[next.phase];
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
        element("doctor-quarantine").hidden = !next.duplicates;
        const missing = element("doctor-missing");
        missing.hidden = summary.hidden || !next.missing_tags;
        missing.textContent = `${n(next.missing_tags)} ${next.missing_tags === 1 ? "song lacks" : "songs lack"} metadata needed for some selected repairs.`;

        const result = element("doctor-result");
        result.hidden = next.phase !== "complete";
        if (phaseChanged && !result.hidden) {
            result.textContent = next.planned ?
                `${n(next.processed)} processed · ${n(next.changed)} changed${next.unresolved ? ` · ${n(next.unresolved)} still missing artwork or lyrics` : ""}` :
                "No changes are ready to apply.";
            if (next.changed) void loadOverview();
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
        if (submitting || document.hidden) return;
        const requestedRevision = revision;
        try {
            const response = await fetch("/library/doctor", { signal: AbortSignal.timeout(5000) });
            if (!response.ok) throw new Error("Could not load Doctor status.");
            const status = await response.json();
            if (!submitting && revision === requestedRevision) {
                if (!state) showError("");
                render(status);
            }
        } catch {
            if (!state) showError("Could not load Doctor status. Retrying…");
        } finally {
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
                signal: AbortSignal.timeout(10000),
            });
            if (!response.ok) throw new Error(await response.text());
            render(await response.json());
        } catch (error) {
            showError(error.message || "Could not start Doctor.");
        } finally {
            submitting = false;
            if (state) render(state);
            schedule(100);
        }
    }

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
        void submit("/library/doctor", {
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
        if (state?.phase === "review" && editedPlan !== state.id) void submit("/library/doctor/optimize", { id: state.id });
    });
    document.addEventListener("visibilitychange", () => { if (!document.hidden) schedule(0); });
    updateFields();
    void loadOverview();
    void refresh();
}
