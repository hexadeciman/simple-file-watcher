FROM rust:1.93-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# Compile dependencies in a reusable layer, independent of application sources.
# The normal image layer cache persists this for each target architecture.
RUN mkdir src && printf 'fn main() {}\n' > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src
COPY src ./src
# COPY can preserve old timestamps; force Cargo to replace the placeholder binary.
RUN touch src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN groupadd --gid 1654 app && useradd --uid 1654 --gid app --no-create-home app \
    && mkdir /data && chown app:app /data
WORKDIR /app
COPY --from=build /src/target/release/filestreamer /usr/local/bin/filestreamer
COPY appsettings.json ./
USER 1654:1654
EXPOSE 8080
ENTRYPOINT ["filestreamer"]
