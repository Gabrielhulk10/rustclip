FROM rust:1.100-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY migrations migrations
COPY src src
RUN cargo build --release --locked

# No shell, no package manager, not root.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/clip-server /clip-server
# The port that Render looks for.
ENV LISTEN=0.0.0.0:10000
EXPOSE 10000
ENTRYPOINT ["/clip-server"]
CMD ["serve"]
