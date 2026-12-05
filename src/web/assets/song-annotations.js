const selector = "[data-annotation-controls]";
const audioUrl = /^\/library\/audio\/[A-Za-z0-9_-]+$/;

function read(controls) {
    return {
        id: controls.dataset.annotationSong,
        rating: Number(controls.dataset.rating),
        favourite: controls.querySelector("[data-annotation-favourite]").getAttribute("aria-pressed") === "true",
    };
}

function render(controls, values) {
    if (!values) {
        delete controls.dataset.annotationSong;
        controls.hidden = true;
        return;
    }
    controls.dataset.annotationSong = values.id;
    controls.dataset.rating = values.rating;
    const favourite = controls.querySelector("[data-annotation-favourite]");
    favourite.setAttribute("aria-pressed", String(values.favourite));
    favourite.toggleAttribute("data-filled", values.favourite);
    for (const star of controls.querySelectorAll("[data-annotation-star]")) {
        const value = Number(star.dataset.annotationStar);
        star.setAttribute("aria-pressed", String(values.rating === value));
        star.toggleAttribute("data-filled", values.rating >= value);
    }
    controls.hidden = false;
}

export function mountSongAnnotations(player) {
    const pending = new Map();
    const loads = new WeakMap();
    const status = document.querySelector("[data-annotation-status]");
    let dismiss;

    function showError() {
        clearTimeout(dismiss);
        status.textContent = "Could not save the song’s rating or favourite in Navidrome.";
        status.classList.remove("ak-visually-hidden");
        dismiss = setTimeout(() => {
            status.textContent = "";
            status.classList.add("ak-visually-hidden");
        }, 4500);
    }

    function matching(id) {
        return document.querySelectorAll(`${selector}[data-annotation-song="${CSS.escape(id)}"]`);
    }

    async function refresh(controls, url) {
        loads.get(controls)?.abort();
        render(controls, null);
        if (!url || !audioUrl.test(url)) {
            delete controls.dataset.annotationUrl;
            return;
        }
        controls.dataset.annotationUrl = url;
        const candidates = document.querySelectorAll(`${selector}[data-annotation-url="${CSS.escape(url)}"]`);
        const source = [...candidates].find(entry => entry !== controls && !entry.hidden);
        if (source) render(controls, read(source));
        const controller = new AbortController();
        loads.set(controls, controller);
        try {
            const response = await fetch(`${url}/annotations`, {
                signal: AbortSignal.any([controller.signal, AbortSignal.timeout(8000)]),
            });
            if (!response.ok) return;
            let values = await response.json();
            const edit = values && pending.get(values.id);
            if (edit) {
                await edit;
                const updated = [...matching(values.id)].find(entry => !entry.hidden);
                if (updated) values = read(updated);
            }
            if (!controller.signal.aborted && controls.dataset.annotationUrl === url) {
                render(controls, values);
            }
        } catch {
            // Keep the values already rendered for this song.
        }
    }

    document.addEventListener("audio-audit:track-source", event => {
        const controls = event.target.closest("[data-song-entry]")?.querySelector(selector);
        const url = event.target.getAttribute("href");
        if (controls && url) void refresh(controls, url);
    });

    document.addEventListener("click", event => {
        const button = event.target.closest?.("[data-annotation-star], [data-annotation-favourite]");
        const controls = button?.closest(selector);
        const id = controls?.dataset.annotationSong;
        if (!id || controls.hidden) return;
        const field = button.hasAttribute("data-annotation-favourite") ? "favourite" : "rating";
        const stars = Number(button.dataset.annotationStar);
        const change = (pending.get(id) ?? Promise.resolve()).then(async () => {
            if (controls.dataset.annotationSong !== id) return;
            const current = read([...matching(id)].find(editor => !editor.hidden) ?? controls);
            const value = field === "favourite" ? !current.favourite : stars === current.rating ? 0 : stars;
            for (const editor of matching(id)) {
                loads.get(editor)?.abort();
                editor.setAttribute("aria-busy", "true");
            }
            try {
                const response = await fetch(`/navidrome/songs/${encodeURIComponent(id)}/annotations`, {
                    method: "POST", headers: { "Content-Type": "application/json" },
                    body: JSON.stringify({ field, value }), signal: AbortSignal.timeout(10000),
                });
                if (!response.ok) throw new Error("Annotation update failed");
                const values = await response.json();
                if (!values) throw new Error("Track is unavailable in Navidrome");
                for (const editor of matching(id)) render(editor, values);
            } catch {
                showError();
            }
        }).finally(() => {
            if (pending.get(id) !== change) return;
            pending.delete(id);
            for (const editor of matching(id)) editor.removeAttribute("aria-busy");
        });
        pending.set(id, change);
    });

    return url => {
        player.removeAttribute("aria-busy");
        void refresh(player, url);
    };
}
