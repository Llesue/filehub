# FileHub is a single static musl binary. This image only packages the
# executable produced by the release workflow; it never compiles Rust.
#
# Build context: repository root.
# Prepare the binary first:
#   mkdir -p docker-context
#   cp target/x86_64-unknown-linux-musl/release/filehub \
#     docker-context/filehub-amd64
#   docker build -f docker/Dockerfile -t filehub:local .

# The layout stage runs on the build platform so multi-arch builds do not
# need QEMU. The final image is still architecture-specific and comes from
# scratch. LAYOUT_IMAGE only needs a shell and coreutils; the default is fine
# for CI and normal builds.
ARG LAYOUT_IMAGE=alpine:3.22
FROM --platform=$BUILDPLATFORM ${LAYOUT_IMAGE} AS layout

RUN mkdir -p /rootfs/data /rootfs/tmp /rootfs/etc/filehub /rootfs/licenses \
    && chown 1000:1000 /rootfs/data /rootfs/tmp \
    && chmod 0700 /rootfs/data /rootfs/tmp \
    && chmod 0755 /rootfs/etc /rootfs/etc/filehub /rootfs/licenses

FROM scratch

ARG TARGETARCH=amd64

LABEL org.opencontainers.image.title="FileHub" \
      org.opencontainers.image.description="Self-hosted file manager" \
      org.opencontainers.image.source="https://github.com/Llesue/filehub" \
      org.opencontainers.image.licenses="MIT"

# /usr/local/bin is where FileHub is installed. Keeping it first in PATH lets
# users add a static ffmpeg/ffprobe to a derived image or bind-mount them at
# runtime.
ENV PATH=/usr/local/bin:/usr/bin:/bin \
    FILEHUB_CONFIG=/etc/filehub/config.json \
    TMPDIR=/tmp

COPY --from=layout --chown=1000:1000 --chmod=0700 /rootfs/data /data
COPY --from=layout --chown=1000:1000 --chmod=0700 /rootfs/tmp /tmp
COPY --from=layout /rootfs/etc /etc
COPY --from=layout /rootfs/licenses /licenses
COPY --chown=1000:1000 --chmod=0755 docker-context/filehub-${TARGETARCH} /usr/local/bin/filehub
COPY --chmod=0444 docker/config.json /etc/filehub/config.json
COPY --chmod=0444 LICENSE /licenses/LICENSE

WORKDIR /data

USER 1000:1000

EXPOSE 8080

STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/local/bin/filehub"]
CMD ["--config", "/etc/filehub/config.json"]
