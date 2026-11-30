FROM alpine:3.23 AS builder
WORKDIR /build
RUN apk add --no-cache cargo build-base git openssl-dev pkgconf
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/root/.cargo/git \
    --mount=type=cache,target=/build/target \
    --mount=type=secret,id=github_token,required=true \
    git config --global credential.https://github.com.helper \
        '!f() { if [ "$1" = get ]; then printf "username=x-access-token\npassword="; cat /run/secrets/github_token; printf "\n"; fi; }; f' \
    && GIT_TERMINAL_PROMPT=0 CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --locked -j 3 --profile compact \
    && cp target/compact/audio-audit /audio-audit

FROM python:3.12-alpine3.23
RUN apk add --no-cache ffmpeg libgcc libssl3 nodejs \
    && pip install --no-cache-dir yt-dlp yt-dlp-ejs
COPY --from=builder /audio-audit /usr/local/bin/audio-audit
EXPOSE 8080
CMD ["audio-audit"]
