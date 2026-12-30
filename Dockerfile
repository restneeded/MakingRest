# The RestMemory server. Build it with deploy/restmemory/update.sh, which tags the image with
# the Git commit. The digests are those of multi-platform images; renew them together with the tags.
FROM rust:1.100.1-trixie@sha256:d8efef4176c256ac3b3a94cb964ce570e37906df5a818b4e8a0993a886b5932f AS build
# Uses the compiler of this image instead of the moving channel of rust-toolchain.toml.
ENV RUSTUP_TOOLCHAIN=1.100.1
WORKDIR /src
COPY . .
RUN cargo build --locked --release --package makingrest-restmemory --bin makingrest-restmemory-server

# Has glibc, libgcc and CA certificates, but no shell or package manager.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=build /src/target/release/makingrest-restmemory-server /usr/local/bin/makingrest-restmemory-server
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/makingrest-restmemory-server"]
CMD ["serve"]
