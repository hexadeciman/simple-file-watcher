# Initial conversion measurements

Measured on December 29, 2026.

## Existing production .NET container (Linux)

- Docker-reported memory: approximately **79 MiB**.
- Proportional process memory: approximately **118 MiB**.

These are different accounting methods, not a minimum/maximum range.

## Rust release executable (local Apple Silicon macOS)

- Release executable size: **3.12 MiB**.
- Process RSS: **8.31–8.61 MiB** over a ten-second smoke check.
- Workload: one atomic JSON replacement per second and one unauthenticated
  HTTP request per second (correctly returning 401).
- SIGTERM shut the process down successfully.

This is a preliminary lightweight-process measurement, **not** an authenticated
production benchmark or a directly comparable Linux container measurement.
Authentication, OIDC fetching, key rotation and WebSocket streaming are covered
separately by automated tests.

## Remaining deployment validation

The local Docker daemon was unavailable, so the container image has not yet
been built or measured. The production service has not been replaced.

Build the Linux image and measure with `docker stats --no-stream` after warm-up,
with the real update cadence, authenticated requests and representative active
WebSocket clients. Use the same metric for the old and new containers before
claiming a percentage saving.
