# ferabido-cove from source: a static musl binary in an image from scratch (E14.3).
#
#   docker build -t ferabido-cove .
#   docker run -d -p 3000:3000 -p 2222:2222 -v ferabido-cove-data:/data ferabido-cove
#
# The release workflow builds its image from the binaries it has already built instead
# (docker/Dockerfile.release): the same image, without compiling twice.

# --- build: Alpine's own toolchain is musl, so the binary is static without any cross setup.
FROM rust:1.100-alpine AS build
RUN apk add --no-cache build-base musl-dev
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p ferabido-cove \
    && cp target/release/ferabido-cove /ferabido-cove

# --- prepare: the data directory with its owner, a tmp directory and the CA certificates for outbound TLS
# (OpenID Connect, SMTP, LDAP). The final image has no shell to do it.
FROM alpine:3.22 AS prepare
RUN apk add --no-cache ca-certificates \
    && install -d -o 65532 -g 65532 -m 0700 /out/data \
    && install -d -m 1777 /out/root/tmp
RUN install -D /etc/ssl/certs/ca-certificates.crt /out/etc/ssl/certs/ca-certificates.crt

FROM scratch
COPY --from=prepare /out/etc /etc
COPY --from=prepare --chown=65532:65532 /out/data /data
# Copying the parent keeps the mode of tmp (1777); `COPY /out/tmp /tmp` would copy only its contents and
# leave /tmp root-owned 0755, where SQLite finds no temporary directory (deleting a repository fails).
COPY --from=prepare /out/root/ /
COPY --from=build /ferabido-cove /ferabido-cove

# Everything the instance owns is in /data. The listen addresses are the container's: publish the ports.
ENV COVE_DATA_DIR=/data \
    COVE_HTTP_LISTEN=0.0.0.0:3000 \
    COVE_SSH_LISTEN=0.0.0.0:2222
VOLUME ["/data"]
EXPOSE 3000 2222
USER 65532:65532
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["/ferabido-cove", "healthcheck"]
ENTRYPOINT ["/ferabido-cove"]
CMD ["serve"]
