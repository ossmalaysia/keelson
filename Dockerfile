# Keelson container image: one static program on a small base.
#   docker build -t keelson .
#   docker run -d -p 127.0.0.1:8080:8080 -v keelson-data:/data keelson
FROM rust:1-alpine AS build
RUN apk add --no-cache build-base
WORKDIR /src
COPY . .
RUN cargo build --release -p keelson && strip target/release/keelson

FROM alpine:3
RUN adduser -D -u 10001 keelson && mkdir /data && chown keelson /data
COPY --from=build /src/target/release/keelson /usr/local/bin/keelson
USER keelson
# Everything that must survive a restart lives in /data: mount a volume there.
VOLUME /data
# The port is 8080 unless the platform sets PORT (or you set KEELSON_PORT).
# KEELSON_IMAGE tells `keelson update` to point at `docker pull` instead.
ENV KEELSON_DATA_DIR=/data KEELSON_HOST=0.0.0.0 KEELSON_IMAGE=ghcr.io/ossmalaysia/keelson
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s CMD wget -qO- "http://127.0.0.1:${KEELSON_PORT:-${PORT:-8080}}/healthz" >/dev/null || exit 1
ENTRYPOINT ["keelson"]
CMD ["serve"]
