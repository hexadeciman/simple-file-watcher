FROM rust:1.93-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN groupadd --gid 1654 app && useradd --uid 1654 --gid app --no-create-home app \
    && mkdir /data && chown app:app /data
WORKDIR /app
COPY --from=build /src/target/release/filestreamer /usr/local/bin/filestreamer
COPY appsettings.json ./
USER 1654:1654
EXPOSE 8080
ENTRYPOINT ["filestreamer"]
