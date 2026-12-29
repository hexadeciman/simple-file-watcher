# FileStreamer

A small Rust service that exposes a changing JSON file over authenticated HTTP
and WebSockets. Built with Axum, Tokio, notify, rustls and jsonwebtoken.

## API

- `GET /data`, with `Authorization: Bearer <supabase-jwt>`, returns the current
  file verbatim as `application/json; charset=utf-8`.
- `/ws?token=<supabase-jwt>` upgrades to a WebSocket. A bearer header is also
  supported. The first message is the current JSON, then changes are pushed.
- Missing/invalid tokens return **401**; a valid token for a different user
  returns **403**. Authentication runs before reading the file or upgrading.
- Unreadable, oversized or invalid JSON returns **500 application/problem+json**
  on HTTP and `{"error":"..."}` on WebSockets. Subsequent valid writes recover.
- An authenticated `/ws` request without a WebSocket upgrade returns **400**.

Supabase **RS256 and ES256** tokens are verified using OIDC discovery and JWKS.
Issuer, audience, expiry, optional not-before, signature and allowed subject are
checked. HS256 tokens are not supported. Clock skew allowance is five minutes,
matching the previous ASP.NET service.

Signing keys are cached for one hour. A new key ID triggers a refresh, with a
one-minute minimum between attempts (including failures). A rotation during that
minute may temporarily return 401 until the next request after the cooldown.
Unavailable authentication metadata fails closed when a refresh is required.
Discovery and JWKS must share the configured HTTPS origin.

## Configuration

The existing CapRover/Compose environment names remain supported:

| Variable | Default / requirement |
|---|---|
| `JsonFile__Path` | `/data/live.json` |
| `Supabase__Url` | Required HTTPS Supabase project URL |
| `Supabase__AllowedUserId` | Required allowed JWT `sub` |
| `Supabase__Audience` | `authenticated` |
| `LISTEN_ADDR` | `0.0.0.0:8080` |
| `ASPNETCORE_URLS` | Legacy single HTTP listener, e.g. `http://+:8080`; used if `LISTEN_ADDR` is absent |
| `MAX_JSON_BYTES` | `1048576` (1 MiB), configurable up to 64 MiB |
| `RUST_LOG` | `filestreamer=info` |

`appsettings.json` and optional `appsettings.Local.json` are read at startup;
environment variables take precedence. Their existing `JsonFile` and `Supabase`
sections are unchanged. The parent directory of the JSON file must exist.
Configuration changes require a restart.

The parent directory is watched rather than the file inode, so atomic renames
from `vitals.sh` work. Events are coalesced over 150 ms. Each WebSocket keeps only
the latest pending snapshot; a slow client may skip intermediate updates and
is disconnected if a write takes more than ten seconds. File reads and incoming
WebSocket messages have size bounds. These bounds replace the previous
unbounded behavior.

## Local development

Install Rust 1.93 (the tested CI/container toolchain), then:

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
cargo run --release --locked
```

Set the required environment variables or create `appsettings.Local.json`:

```json
{
  "JsonFile": {"Path": "/absolute/path/to/vitals.json"},
  "Supabase": {
    "Url": "https://your-project.supabase.co",
    "AllowedUserId": "your-user-id",
    "Audience": "authenticated"
  }
}
```

```sh
curl http://localhost:8080/data \
  -H "Authorization: Bearer <supabase-jwt>"
```

Tests use locally generated signing keys and a loopback OIDC provider; no real
Supabase credentials or external authentication service are needed.

## Docker / CapRover

```sh
docker compose up --build
```

Compose reads these values from `.env` (not committed):

```dotenv
HOST_PORT=8080
HOST_JSON_DIR=/var/lib/simple-file-watcher/vitals-output
CONTAINER_JSON_DIR=/data
JSON_FILE_PATH=/data/vitals.json
SUPABASE_URL=https://your-project.supabase.co
ALLOWED_USER_ID=your-user-id
SUPABASE_AUDIENCE=authenticated
```

The image contains a release Rust executable, runs as UID/GID **1654**, and
listens on **8080**. Mount the JSON directory read-only and make files readable
by that UID. TLS terminates at CapRover; outbound HTTPS uses rustls with bundled
trust roots. Local configuration and `.env` files are excluded from the image.

GitHub Actions tests the Rust implementation on a native `ubuntu-24.04-arm`
runner, builds only `linux/arm64` for the Hetzner server, pushes to GHCR,
and deploys through the existing secrets:

- `CAPROVER_SERVER`
- `CAPROVER_APP`
- `CAPROVER_APP_TOKEN`

CI restores Cargo downloads and compiled test dependencies using `rust-cache`.
Docker Buildx imports/exports a separate GitHub Actions cache (v2, `mode=max`)
including intermediate ARM64 dependency layers. Application
source changes reuse those layers; changes to Cargo manifests or the builder
image rebuild them. The first successful run populates the caches; GitHub
retention and eviction policies still apply. Builds run natively without QEMU.
The cache also imports the former multi-architecture cache as a migration
fallback; new cache exports use the ARM64-specific scope.

Pushes to `main` and manual workflow dispatch deploy automatically. The GHCR
package must be public or CapRover must have registry read credentials.
The existing `captain-definition`, port, mount and application environment
variables remain compatible. The former .NET implementation remains in Git
history for comparison or rollback.

Before replacing production, record its current image reference. Compare memory
using the same measurement (e.g. `docker stats --no-stream`) with representative
authenticated HTTP traffic and WebSocket clients after warm-up. Local macOS
RSS and Linux container memory are not directly comparable.
