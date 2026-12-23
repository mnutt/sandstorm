FROM debian:trixie-slim AS toolchain
RUN apt-get update && apt-get install -y --no-install-recommends \
    bison build-essential ca-certificates cmake curl discount file flex git gnupg \
    golang-go libarchive-tools libcap-dev locales m4 perl python3 strace unzip \
    xz-utils zip zlib1g-dev && rm -rf /var/lib/apt/lists/*
# The standard MongoDB 7 binary needs libssl.so.1.1 and libcrypto.so.1.1.
# make-bundle.sh copies both into the bundle using ldd.
RUN curl -fsSL https://archive.debian.org/debian-security/pool/updates/main/o/openssl/libssl1.1_1.1.1w-0+deb11u8_amd64.deb -o /tmp/libssl1.1.deb \
    && echo 'dcc68a543de6cb955a57077b66dcdb15f61d1e31e072f2c6cc4082c37da1b00d  /tmp/libssl1.1.deb' | sha256sum -c - \
    && dpkg -i /tmp/libssl1.1.deb && rm /tmp/libssl1.1.deb
RUN useradd -m -u 1000 -s /bin/bash sandstorm && install -d -o sandstorm /src
USER sandstorm
ENV HOME=/home/sandstorm USER=sandstorm PATH=/home/sandstorm/.meteor:$PATH
WORKDIR /src
COPY --chown=sandstorm shell/.meteor/release shell/.meteor/release
RUN curl -fsSL "https://install.meteor.com/?release=$(cut -d@ -f2 shell/.meteor/release)" -o /tmp/meteor-install \
    && sh /tmp/meteor-install && rm /tmp/meteor-install

FROM toolchain AS build
COPY --chown=sandstorm . .
ARG PARALLEL=4
RUN test -f deps/capnproto/c++/src/kj/common.h || { echo 'Run git submodule update --init first' >&2; exit 1; }
RUN make PARALLEL="$PARALLEL" tmp/ekam-bin deps/boringssl/build/libssl.a deps/libsodium/build/src/libsodium/.libs/libsodium.a
RUN make PARALLEL="$PARALLEL" tmp/.ekam-run
RUN make PARALLEL="$PARALLEL" fast

FROM build AS development
RUN ln -s "$(./find-meteor-dev-bundle.sh)" "$HOME/dev_bundle"
ENV PATH=/src/tests/node_modules/.bin:/home/sandstorm/dev_bundle/bin:$PATH
RUN cd tests && npm install --no-audit --no-fund
RUN make PARALLEL="$PARALLEL" test-app.spk tests/assets/meteor-testapp.spk
# Cache the browser pair pinned by Nightwatch and its external test fixtures.
USER root
RUN apt-get update && apt-get install -y --no-install-recommends \
    fonts-liberation libasound2t64 libatk-bridge2.0-0t64 libatspi2.0-0t64 libcups2t64 \
    libgbm1 libgtk-3-0t64 libnss3 libxss1 xdg-utils && rm -rf /var/lib/apt/lists/*
USER sandstorm
RUN set -eu; cd tests; \
    version=$(sed -n 's/^chrome_version=//p' run-tests.sh); test -n "$version"; \
    for product in chrome chromedriver; do \
      binary=$(browsers install "$product@$version" --path "$PWD/.browsers" --format '{{path}}'); \
      "$binary" --version; ln -s "$binary" "node_modules/.bin/$product"; \
    done
RUN set -eu; for app in ssjekyll5 ssjekyll6 ssjekyll7; do \
      curl -fsSL "https://dl.sandstorm.org/testapps/$app.spk" -o "tests/assets/$app.spk"; \
    done
CMD ["/bin/bash"]

FROM debian:trixie-slim AS runtime
RUN useradd -u 1000 -m -d /opt/sandstorm sandstorm
WORKDIR /opt/sandstorm
COPY --from=build /src/bundle/ latest/
COPY docker/start.sh /usr/local/bin/start-sandstorm
USER sandstorm
RUN mkdir var tmp && ln -s latest/sandstorm sandstorm
EXPOSE 6080
ENTRYPOINT ["/bin/sh", "/usr/local/bin/start-sandstorm"]
