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
