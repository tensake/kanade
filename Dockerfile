FROM alpine:3.23 AS builder
WORKDIR /build
RUN apk add --no-cache cargo build-base git openssh-client openssl-dev pkgconf
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/root/.cargo/git \
    --mount=type=cache,target=/build/target \
    --mount=type=secret,id=github_token \
    --mount=type=ssh \
    if [ -n "$SSH_AUTH_SOCK" ]; then \
        mkdir -p /root/.ssh \
        && printf '%s\n' 'github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl' > /root/.ssh/known_hosts \
        && git config --global url.ssh://git@github.com/tensake/aikyatchi.insteadOf https://github.com/kouzan-org/aikyatchi; \
    elif [ -s /run/secrets/github_token ]; then \
        git config --global credential.https://github.com.helper \
            '!f() { if [ "$1" = get ]; then printf "username=x-access-token\npassword="; cat /run/secrets/github_token; printf "\n"; fi; }; f'; \
    else \
        echo 'Supply the github_token build secret or an SSH agent with access to Aikyatchi' >&2; \
        exit 1; \
    fi \
    && GIT_TERMINAL_PROMPT=0 CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --locked -j 3 --profile compact \
    && cp target/compact/audio-audit /audio-audit

FROM python:3.12-alpine3.23
RUN apk add --no-cache ffmpeg libgcc libssl3 nodejs \
    && pip install --no-cache-dir yt-dlp yt-dlp-ejs
COPY --from=builder /audio-audit /usr/local/bin/audio-audit
EXPOSE 8080
CMD ["audio-audit"]
