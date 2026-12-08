# syntax=docker/dockerfile:1
# Контекст сборки это корень проекта:
#     docker build -t batek-rs-tg .
#
# target/ и реестр cargo живут в кэше BuildKit, а не в слое образа. Иначе
# каждая правка исходников пересобирала весь крейт: слой target не
# переиспользуется между сборками. Кэш переживает пересборку, но не
# `docker builder prune`.
FROM rust:1-alpine AS builder
WORKDIR /build
RUN apk add --no-cache build-base pkgconf

COPY Cargo.toml Cargo.lock ./
COPY src ./src

# Бинарник копируется из кэша в обычный слой: содержимое cache mount в образ
# не попадает, поэтому COPY --from следующей стадии его бы не увидел.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked \
    && cp target/release/batek-rs-tg /build/batek-rs-tg

FROM alpine:3.22
ARG YTDLP_VERSION=2026.12.06
# Контрольная сумма конкретного релиза: без неё подменённый бинарник на
# GitHub или в зеркале попадёт в образ молча.
ARG YTDLP_SHA256=de21a46c4d117fcf3f5385772a25e906923718a0d9540a5826abb8c77eeead80
RUN apk add --no-cache ca-certificates curl \
    && curl --proto '=https' --tlsv1.2 --http1.1 --retry 3 --retry-delay 2 \
       --retry-all-errors -fsSL -o /usr/local/bin/yt-dlp \
       "https://github.com/yt-dlp/yt-dlp/releases/download/${YTDLP_VERSION}/yt-dlp_musllinux" \
    && echo "$YTDLP_SHA256  /usr/local/bin/yt-dlp" | sha256sum -c - \
    && chmod 0755 /usr/local/bin/yt-dlp \
    && apk del curl \
    && addgroup -g 10001 batek \
    && adduser -S -D -H -u 10001 -G batek -h /app batek

WORKDIR /app
RUN chown batek:batek /app
COPY --from=builder /build/batek-rs-tg /usr/local/bin/batek-rs-tg
COPY --chown=batek:batek music/ /app/music/
COPY --chown=batek:batek fotos/ /app/fotos/
COPY --chown=batek:batek video/ /app/video/

ENV BATEK_ROOT=/app
USER batek
ENTRYPOINT ["batek-rs-tg"]
