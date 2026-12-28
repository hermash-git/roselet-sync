# The whole image is one static program: no shell, no system, nothing else to update.
FROM --platform=$BUILDPLATFORM rust:1-slim AS build
ARG TARGETARCH
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
# No C code in the dependencies: the linker of Rust is enough for both architectures.
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-musl ;; \
        arm64) target=aarch64-unknown-linux-musl ;; \
        *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    rustup target add "$target"; \
    RUSTFLAGS="-C linker=rust-lld" cargo build --release --locked --target "$target"; \
    mkdir -p /out/data; \
    cp "target/$target/release/roselet-sync" /out/

FROM scratch
COPY --from=build /out/roselet-sync /roselet-sync
COPY --from=build --chown=65532:65532 /out/data /data
USER 65532:65532
ENV ROSELET_SYNC_DATA=/data ROSELET_SYNC_LISTEN=0.0.0.0:8470
VOLUME /data
EXPOSE 8470
HEALTHCHECK --interval=60s --timeout=5s --start-period=5s CMD ["/roselet-sync", "health"]
ENTRYPOINT ["/roselet-sync"]
CMD ["serve"]
