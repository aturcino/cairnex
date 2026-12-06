# Cairnex image (SPEC-004 section 10). Built from a prebuilt static Linux
# binary placed next to this file as ./cairnex (the release workflow does that):
#
#   docker build -t cairnex .
#   docker run --rm -p 127.0.0.1:4318:4318 -p 127.0.0.1:4317:4317 \
#     -e CAIRNEX_DEV=1 -v cairnex-data:/data cairnex
#
# The server listens on 0.0.0.0 inside the container, so it needs an API key:
# pass -e CAIRNEX_API_KEY=... or -e CAIRNEX_DEV=1 (a random key is generated
# and printed once).
FROM busybox:stable AS data
RUN mkdir /data && chown 65532:65532 /data

FROM gcr.io/distroless/static-debian12:nonroot
COPY --chown=65532:65532 --from=data /data /data
COPY cairnex /usr/local/bin/cairnex
VOLUME /data
EXPOSE 4317 4318
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/cairnex"]
CMD ["--listen", "0.0.0.0:4318", "--grpc-listen", "0.0.0.0:4317", "--data-dir", "/data"]
