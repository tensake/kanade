import { mountSongAnnotations } from "./song-annotations.js";

const panel = document.querySelector("[data-audio-player]");
if (panel) mountPlayer(panel);

function recoverArtwork(image) {
    if (!(image instanceof HTMLImageElement) || !image.hasAttribute("data-song-artwork")) return;
    const fallback = image.dataset.artworkFallback;
    const video = image.dataset.videoArtwork;
    if (fallback && image.getAttribute("src") !== fallback) {
        delete image.dataset.artworkFallback;
        image.dataset.localArtwork = "";
        image.src = fallback;
    } else if (video && image.getAttribute("src") !== video) {
        delete image.dataset.videoArtwork;
        image.removeAttribute("data-local-artwork");
        image.src = video;
    } else {
        image.hidden = true;
    }
}
document.addEventListener("error", event => recoverArtwork(event.target), true);
function recoverLoadedArtwork() {
    for (const image of document.querySelectorAll("img[data-song-artwork][src]")) {
        if (image.complete && !image.naturalWidth) recoverArtwork(image);
    }
}
recoverLoadedArtwork();
window.addEventListener("kanade:navigated", recoverLoadedArtwork);

function mountPlayer(panel) {
    const audio = panel.querySelector("audio");
    const title = panel.querySelector(".ak-music-track strong");
    const bufferingStatus = panel.querySelector(".ak-music-controls > [role='status']");
    const timeline = panel.querySelector("[data-ak-player-timeline]");
    const seek = timeline.querySelector("[data-ak-player-scrubber]");
    const bufferedTrack = timeline.querySelector("[data-side='after'] .ak-player-segment-track");
    const time = panel.querySelector("[data-ak-player-time]");
    const elapsed = time.querySelector(".ak-player-time-current");
    const total = time.querySelector(".ak-player-time-total");
    const volume = panel.querySelector(".ak-player-volume-slider");
    const mute = panel.querySelector("[data-ak-player-volume] button");
    const error = panel.querySelector("[data-player-error]");
    const close = panel.querySelector("[data-player-close]");
    const control = label => panel.querySelector(`button[aria-label="${label}"]`);
    const previous = control("Previous track");
    const playButton = control("Play");
    const next = control("Next track");
    const annotations = panel.querySelector("[data-annotation-controls]");
    next.closest(".ak-player-group").after(annotations);
    const loadAnnotations = mountSongAnnotations(annotations);
    const shuffleButton = control("Shuffle");
    const repeatButton = control("Repeat queue");
    const storageKey = "kanade.playback";
    const volumeKey = "kanade.volume";
    const mediaSession = navigator.mediaSession;
    const volumeCurve = Math.log(100);
    const volumeScale = Math.expm1(volumeCurve);
    const gainFromSlider = position => Math.expm1(position * volumeCurve) / volumeScale;
    const sliderFromGain = gain => Math.log1p(gain * volumeScale) / volumeCurve;
    const media = { play: "m8 5 12 7-12 7z", pause: "M8 5v14m8-14v14" };
    const speaker = "M11 5 6 9H3v6h3l5 4z";
    let queue = [];
    let order = [];
    let current;
    let origin;
    let wanted = false;
    let compatible = false;
    let shuffle = false;
    let repeat = false;
    let remaining = false;
    let seekOnLoad = 0;
    let request = 0;
    let reportedTrack;
    let listen = {};
    function resetListen() {
        listen = { seconds: 0, previous: null, sent: false };
    }
    resetListen();
    audio.addEventListener("timeupdate", () => {
        const position = audio.currentTime;
        const delta = position - (listen.previous ?? position);
        listen.previous = position;
        if (!current || audio.paused || audio.seeking || listen.sent || !Number.isFinite(audio.duration)) return;
        if (delta > 0 && delta < 3) listen.seconds += delta;
        if (listen.seconds < Math.min(240, audio.duration / 2)) return;
        listen.sent = true;
        const event = listen;
        fetch(current.url + "/listen", { method: "POST", keepalive: true })
            .then(response => { if (!response.ok) event.sent = false; })
            .catch(() => { event.sent = false; });
    });
    audio.addEventListener("seeking", () => { listen.previous = null; });
    audio.addEventListener("ended", resetListen);
    let playbackReport = Promise.resolve();
    let navidromeReport = Promise.resolve();
    let navidromeState;

    function reportNavidrome(state, { force = false, final = false } = {}) {
        const url = current?.url;
        if (!url?.startsWith("/library/audio/") || (!force && (state === navidromeState || (state !== "playing" && !navidromeState)))) return;
        navidromeState = state === "stopped" ? undefined : state;
        const body = JSON.stringify({
            state, position_ms: Math.max(0, Math.round(audio.currentTime * 1000)), rate: audio.playbackRate,
        });
        const send = () => fetch(`${url}/playback`, {
            method: "POST", headers: { "Content-Type": "application/json" },
            body, keepalive: true, signal: AbortSignal.timeout(15000),
        }).catch(() => {});
        if (final) void send();
        else navidromeReport = navidromeReport.then(send);
    }

    const mediaActions = {
        play: resume,
        pause,
        stop: () => closePlayer(false),
        previoustrack: () => advance(-1),
        nexttrack: () => advance(1),
        seekbackward: ({ seekOffset = 10 }) => seekTo(audio.currentTime - seekOffset),
        seekforward: ({ seekOffset = 10 }) => seekTo(audio.currentTime + seekOffset),
        seekto: ({ seekTime }) => seekTo(seekTime),
    };

    function syncMediaTrack() {
        if (!mediaSession) return;
        if (current && typeof MediaMetadata === "function") {
            const { title, artist, album, artwork } = current;
            // Track artwork comes from the song row's resolved image URL.
            const covers = typeof artwork === "string" && /^https?:\/\//.test(artwork) ? [{ src: artwork }] : [];
            mediaSession.metadata = new MediaMetadata({ title, artist, album: album ?? "", artwork: covers });
        } else {
            mediaSession.metadata = null;
        }
        for (const [action, handler] of Object.entries(mediaActions)) {
            const skipsTrack = action === "previoustrack" || action === "nexttrack";
            try {
                mediaSession.setActionHandler(action, current && (!skipsTrack || queue.length > 1) ? handler : null);
            } catch {
                // Browser support varies by action.
            }
        }
        syncMediaPlayback();
    }

    function syncMediaPlayback() {
        if (mediaSession) {
            mediaSession.playbackState = !current ? "none" : audio.paused || audio.ended ? "paused" : "playing";
        }
    }

    function syncMediaPosition() {
        if (!mediaSession?.setPositionState) return;
        const { duration, currentTime, playbackRate } = audio;
        if (current && Number.isFinite(duration) && duration > 0 && playbackRate !== 0) {
            mediaSession.setPositionState({ duration, playbackRate, position: Math.min(currentTime, duration) });
        } else {
            mediaSession.setPositionState();
        }
    }

    function seekTo(position) {
        if (!Number.isFinite(position) || !Number.isFinite(audio.duration) || audio.duration <= 0) return;
        audio.currentTime = Math.max(0, Math.min(position, audio.duration));
        syncTime();
        syncMediaPosition();
    }

    function clock(seconds) {
        const whole = Math.floor(Math.max(0, Number.isFinite(seconds) ? seconds : 0));
        const two = number => String(number).padStart(2, "0");
        const minutes = Math.floor(whole / 60);
        return minutes >= 60
            ? `${Math.floor(minutes / 60)}:${two(minutes % 60)}:${two(whole % 60)}`
            : `${two(minutes)}:${two(whole % 60)}`;
    }

    function setControl(button, label, glyph) {
        button.setAttribute("aria-label", label);
        const tooltip = button.parentElement.querySelector(".ak-player-tooltip span");
        const overflow = button.querySelector(".ak-player-overflow-label");
        if (tooltip) tooltip.textContent = label;
        if (overflow) overflow.textContent = label;
        if (glyph) button.querySelector("svg path").setAttribute("d", glyph);
    }

    function setPressed(button, active) {
        button.setAttribute("aria-pressed", String(active));
        button.toggleAttribute("data-active", active);
    }

    function syncPlay() {
        setControl(playButton, wanted ? "Pause" : "Play", wanted ? media.pause : media.play);
    }

    function syncRows() {
        for (const link of document.querySelectorAll("[data-play-track][aria-current]")) {
            link.removeAttribute("aria-current");
        }
        if (!current) return;
        for (const link of document.querySelectorAll(`[data-play-track][href="${CSS.escape(current.url)}"]`)) {
            if (current.queueKey && trackFromLink(link)?.queueKey !== current.queueKey) continue;
            link.setAttribute("aria-current", "true");
        }
    }

    function buffering(active) {
        timeline.toggleAttribute("data-buffering", active);
        const message = active ? "Buffering audio" : "";
        if (bufferingStatus.textContent !== message) bufferingStatus.textContent = message;
    }

    function message(text = "") {
        error.textContent = text;
        error.hidden = !text;
    }

    function syncTime() {
        const duration = Number.isFinite(audio.duration) && audio.duration > 0 ? audio.duration : 0;
        const position = duration ? Math.min(audio.currentTime, duration) : 0;
        seek.disabled = !duration;
        timeline.toggleAttribute("data-disabled", !duration);
        timeline.dataset.duration = duration;
        seek.max = duration;
        seek.value = position;
        seek.setAttribute("aria-valuetext", `${clock(position)} of ${clock(duration)}`);
        timeline.style.setProperty("--ak-player-progress", duration ? position / duration : 0);
        elapsed.textContent = remaining ? `-${clock(duration - position)}` : clock(position);
        total.textContent = clock(duration);
    }

    function syncBuffered() {
        const duration = audio.duration;
        const ranges = [];
        if (Number.isFinite(duration) && duration > 0) {
            for (let index = 0; index < audio.buffered.length; index++) {
                const start = Math.min(audio.buffered.start(index), duration);
                const end = Math.min(audio.buffered.end(index), duration);
                const part = document.createElement("span");
                part.className = "ak-player-segment-buffer";
                part.style.insetInlineStart = `${start / duration * 100}%`;
                part.style.inlineSize = `${(end - start) / duration * 100}%`;
                ranges.push(part);
            }
        }
        bufferedTrack.replaceChildren(...ranges);
    }

    function syncVolume() {
        volume.value = audio.muted ? 0 : sliderFromGain(audio.volume);
        const level = volume.valueAsNumber;
        const percent = `${Math.round(level * 100)}%`;
        volume.setAttribute("aria-valuetext", percent);
        volume.style.setProperty("--ak-volume-fill", percent);
        const waves = level === 0 ? "M22 9l-6 6M16 9l6 6"
            : level < .5 ? "M15.5 8.5a5 5 0 0 1 0 7"
                : "M15.5 8.5a5 5 0 0 1 0 7M18.8 5.8a9 9 0 0 1 0 12.4";
        setControl(mute, level === 0 ? "Unmute" : "Mute", speaker + waves);
        mute.setAttribute("aria-pressed", String(audio.muted));
    }

    function saveVolume() {
        try {
            localStorage.setItem(volumeKey, JSON.stringify({ volume: audio.volume, muted: audio.muted }));
        } catch {}
    }

    function readStorage(storage, key) {
        try { return JSON.parse(window[storage].getItem(key)); } catch { return null; }
    }

    function fail(text) {
        wanted = false;
        syncPlay();
        buffering(false);
        message(text);
    }

    function fallback() {
        if (!current || compatible) return false;
        const resume = wanted;
        const from = seekOnLoad || audio.currentTime;
        loadSource(true, resume, from);
        return true;
    }

    function play() {
        if (!current) return;
        const attempt = ++request;
        wanted = true;
        syncPlay();
        buffering(audio.readyState < HTMLMediaElement.HAVE_FUTURE_DATA);
        message();
        audio.play().catch(reason => {
            if (attempt !== request || !wanted) return;
            if (reason.name === "NotSupportedError" && fallback()) return;
            fail(reason.name === "NotAllowedError" ? "Press Play to resume." : "Could not play this song. Try again or choose another.");
        });
    }

    function pause() {
        request++;
        wanted = false;
        audio.pause();
        reportNavidrome("paused");
        syncMediaPlayback();
        syncPlay();
        buffering(false);
    }

    function resume() {
        if (audio.error && current) loadSource(compatible, true, audio.currentTime);
        else play();
    }

    function loadSource(useCompatible, autoplay, from) {
        pause();
        compatible = useCompatible;
        seekOnLoad = Number.isFinite(from) && from > 0 ? from : 0;
        const url = new URL(current.url, location.origin);
        if (compatible) url.searchParams.set("compatible", "true");
        audio.src = url.href;
        audio.preload = "metadata";
        mediaSession?.setPositionState?.();
        syncTime();
        syncBuffered();
        message();
        if (autoplay) play();
    }

    function choose(track, autoplay = true, from = 0) {
        const changed = trackKey(current) !== trackKey(track);
        if (changed) {
            reportNavidrome("stopped");
            reportedTrack = undefined;
            resetListen();
        }
        current = track;
        if (changed) loadAnnotations(track.url);
        panel.hidden = false;
        title.textContent = track.artist ? `${track.title} · ${track.artist}` : track.title;
        title.title = title.textContent;
        previous.disabled = next.disabled = shuffleButton.disabled = queue.length < 2;
        syncRows();
        if (changed || audio.error) {
            loadSource(Boolean(track.mime && !audio.canPlayType(track.mime)), autoplay, from);
        } else if (autoplay && !wanted) {
            play();
        }
        syncMediaTrack();
    }

    function setOrder(track) {
        order = [...queue];
        if (!shuffle) return;
        order = order.filter(entry => trackKey(entry) !== trackKey(track));
        for (let index = order.length - 1; index > 0; index--) {
            const pick = Math.floor(Math.random() * (index + 1));
            [order[index], order[pick]] = [order[pick], order[index]];
        }
        order.unshift(track);
    }

    function advance(direction, ended = false) {
        if (!current) return;
        const index = order.findIndex(track => trackKey(track) === trackKey(current)) + direction;
        if (ended && index === order.length && !repeat) {
            pause();
            return;
        }
        const track = order.at((index + order.length) % order.length);
        if (trackKey(track) === trackKey(current) && ended) {
            audio.currentTime = 0;
            play();
        } else if (track) {
            choose(track, ended || wanted);
        }
    }

    function trackKey(track) {
        return track?.queueKey ?? track?.url;
    }

    function validTrack(track) {
        return track && typeof track.url === "string"
            && /^(?:\/library\/audio\/[A-Za-z0-9_-]+|\/discover\/stream\/(?:[A-Za-z0-9]|%[A-Fa-f0-9]{2})+)$/.test(track.url)
            && (track.queueKey === undefined || typeof track.queueKey === "string")
            && typeof track.title === "string" && typeof track.artist === "string" && typeof track.mime === "string";
    }

    function trackFromLink(link) {
        const cover = link.parentElement.querySelector("[data-song-artwork]:not([hidden])");
        const url = link.getAttribute("href");
        const position = link.closest("[data-playlist-position]")?.dataset.playlistPosition;
        const track = {
            url,
            queueKey: position === undefined ? undefined : `${location.pathname}:${position}:${url}`,
            title: link.dataset.title,
            artist: link.dataset.artist ?? "",
            album: link.dataset.album ?? "",
            mime: link.dataset.mime ?? "",
            artwork: cover?.src,
        };
        return validTrack(track) ? track : null;
    }

    audio.addEventListener("playing", () => {
        reportNavidrome("playing");
        const url = current?.url;
        if (!url?.startsWith("/library/audio/") || reportedTrack === url) return;
        reportedTrack = url;
        playbackReport = playbackReport.then(async () => {
            try {
                const response = await fetch(`${url}/played`, {
                    method: "POST", keepalive: true, signal: AbortSignal.timeout(5000),
                });
                if (!response.ok) throw new Error("Could not record playback");
                if (response.status === 200) window.dispatchEvent(new Event("kanade:watch-played"));
            } catch {
                if (reportedTrack === url) reportedTrack = undefined;
            }
        });
    });

    document.addEventListener("click", event => {
        if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        const hit = event.target;
        if (!(hit instanceof Element)) return;
        const control = hit.closest("a,button,input,select,textarea,label,summary");
        const link = control?.matches("[data-play-track]") ? control
            : !control && hit.closest("[data-song-entry]")?.querySelector("[data-play-track][href]");
        if (!link) return;
        const track = trackFromLink(link);
        if (!track) return;
        event.preventDefault();
        origin = link;
        const links = link.closest("[data-player-queue]")?.querySelectorAll("[data-play-track][href]") ?? [link];
        queue = [...new Map(Array.from(links, trackFromLink).filter(Boolean).map(item => [trackKey(item), item])).values()];
        setOrder(track);
        choose(track);
    });
    window.addEventListener("kanade:navigated", syncRows);

    for (const event of ["timeupdate", "durationchange", "seeked"]) audio.addEventListener(event, syncTime);
    for (const event of ["progress", "durationchange"]) audio.addEventListener(event, syncBuffered);
    for (const event of ["durationchange", "seeked", "ratechange"]) audio.addEventListener(event, syncMediaPosition);
    for (const event of ["play", "pause", "ended"]) audio.addEventListener(event, syncMediaPlayback);
    audio.addEventListener("loadedmetadata", () => {
        if (seekOnLoad && Number.isFinite(audio.duration)) {
            audio.currentTime = Math.min(seekOnLoad, audio.duration);
            seekOnLoad = 0;
        }
        syncTime();
        syncBuffered();
        syncMediaPosition();
    });
    for (const event of ["playing", "canplay", "seeked"]) audio.addEventListener(event, () => buffering(false));
    for (const event of ["waiting", "seeking"]) audio.addEventListener(event, () => buffering(wanted));
    audio.addEventListener("pause", () => {
        if (audio.paused && !audio.ended && !audio.error && audio.readyState > 0) pause();
    });
    audio.addEventListener("ended", () => {
        if (!audio.ended) return;
        reportNavidrome("stopped");
        advance(1, true);
    });
    for (const event of ["seeked", "ratechange"]) {
        audio.addEventListener(event, () => {
            if (!audio.paused && navidromeState === "playing") reportNavidrome("playing", { force: true });
        });
    }
    window.setInterval(() => {
        if (!audio.paused && !audio.ended && navidromeState === "playing") reportNavidrome("playing", { force: true });
    }, 20000);
    audio.addEventListener("volumechange", syncVolume);
    audio.addEventListener("error", () => {
        if (!current || !audio.error) return;
        if ((audio.error.code === 3 || audio.error.code === 4) && fallback()) return;
        fail("Could not play this song. Try again or choose another.");
    });
    seek.addEventListener("input", () => seekTo(seek.valueAsNumber));
    time.addEventListener("click", () => {
        remaining = !remaining;
        time.toggleAttribute("data-remaining", remaining);
        time.setAttribute("aria-label", remaining ? "Remaining playback time; click to show elapsed time" : "Elapsed playback time; click to show remaining time");
        time.title = remaining ? "Click to show elapsed time" : "Click to show remaining time";
        syncTime();
    });
    volume.addEventListener("input", () => {
        audio.volume = gainFromSlider(volume.valueAsNumber);
        audio.muted = false;
        syncVolume();
        saveVolume();
    });
    mute.addEventListener("click", () => {
        if (audio.volume === 0) { audio.volume = gainFromSlider(.5); audio.muted = false; }
        else audio.muted = !audio.muted;
        syncVolume();
        saveVolume();
    });
    playButton.addEventListener("click", () => {
        if (wanted) pause();
        else resume();
    });
    previous.addEventListener("click", () => advance(-1));
    next.addEventListener("click", () => advance(1));
    shuffleButton.addEventListener("click", () => { shuffle = !shuffle; setPressed(shuffleButton, shuffle); setOrder(current); });
    repeatButton.addEventListener("click", () => { repeat = !repeat; setPressed(repeatButton, repeat); });
    function closePlayer(restoreFocus) {
        reportNavidrome("stopped");
        pause();
        current = null;
        loadAnnotations(null);
        syncRows();
        syncMediaTrack();
        syncMediaPosition();
        audio.removeAttribute("src");
        audio.load();
        panel.hidden = true;
        try { sessionStorage.removeItem(storageKey); } catch {}
        if (!restoreFocus) return;
        if (origin?.isConnected && !origin.hidden) origin.focus();
        else {
            const heading = document.querySelector("main h1");
            if (heading) { heading.tabIndex = -1; heading.focus(); }
        }
    }
    close.addEventListener("click", () => closePlayer(true));
    new ResizeObserver(() => {
        panel.closest(".app").style.setProperty("--floating-audio-height", `${panel.offsetHeight}px`);
    }).observe(panel);

    window.addEventListener("pagehide", () => {
        if (!current) return;
        reportNavidrome("stopped", { final: true });
        try {
            sessionStorage.setItem(storageKey, JSON.stringify({ queue, order, current, wanted,
                position: seekOnLoad || audio.currentTime, shuffle, repeat }));
        } catch {}
    });
    const saved = readStorage("sessionStorage", storageKey);
    const preferences = readStorage("localStorage", volumeKey);
    const initialVolume = Number.isFinite(preferences?.volume) ? preferences : saved;
    if (Number.isFinite(initialVolume?.volume)) {
        audio.volume = Math.max(0, Math.min(1, initialVolume.volume));
        audio.muted = initialVolume.muted === true;
        if (initialVolume === saved) saveVolume();
    }
    syncVolume();
    try {
        if (validTrack(saved?.current)) {
            queue = Array.isArray(saved.queue) ? saved.queue.filter(validTrack) : [];
            if (!queue.some(track => trackKey(track) === trackKey(saved.current))) queue.unshift(saved.current);
            const allowed = new Set(queue.map(trackKey));
            order = Array.isArray(saved.order) ? saved.order.filter(track => validTrack(track) && allowed.has(trackKey(track))) : [];
            if (order.length !== queue.length) order = [...queue];
            shuffle = saved.shuffle === true;
            repeat = saved.repeat === true;
            setPressed(shuffleButton, shuffle);
            setPressed(repeatButton, repeat);
            choose(saved.current, saved.wanted === true, saved.position);
        }
    } catch {}
}
