# The Windows build and test image (contrib/windows/cargo.sh): the Rust this machine has, with
# the x86_64-pc-windows-gnu target, MinGW-w64 for the C the crates build (aws-lc, SQLite,
# OpenSSL), and Wine to run the test binaries. Nothing of it is installed on the machine, and
# Wine runs in the container, so no window reaches the desktop. KVERO_WINE tells the tests that
# they run under Wine (kvero_testkit::wine).
FROM rust:1.99.1-slim-trixie

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      gcc-mingw-w64-x86-64-posix g++-mingw-w64-x86-64-posix \
      wine wine64 make perl \
 && rm -rf /var/lib/apt/lists/* \
 && update-alternatives --set x86_64-w64-mingw32-gcc /usr/bin/x86_64-w64-mingw32-gcc-posix \
 && update-alternatives --set x86_64-w64-mingw32-g++ /usr/bin/x86_64-w64-mingw32-g++-posix \
 && rustup target add x86_64-pc-windows-gnu \
 && rustup component add clippy rustfmt

# The user the script runs as owns the caches and the Wine prefix, which live in volumes; a new
# volume takes its folder's owner from here.
ARG UID=1000
ARG GID=1000
RUN mkdir -p /cache/cargo /cache/target /cache/wine /cache/home \
 && chown -R ${UID}:${GID} /cache

ENV CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    CARGO_BUILD_TARGET=x86_64-pc-windows-gnu \
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc-posix \
    CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine \
    CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix \
    CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix \
    AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar \
    WINEPREFIX=/cache/wine \
    WINEDEBUG=-all \
    WINEDLLOVERRIDES="mscoree,mshtml=" \
    HOME=/cache/home \
    KVERO_WINE=1

# The Wine prefix, made whole here, which each new prefix volume starts as a copy of. One that a
# test run made for itself would be cut off with its container before Wine wrote its registry
# out, and lack the crypto providers (an empty certificate store, no hashing).
USER ${UID}:${GID}
RUN wineboot --init && wineserver -w && test -s /cache/wine/system.reg

# MinGW's own DLLs (winpthread, libgcc), for the test binaries Wine runs.
ENV WINEPATH="Z:\\usr\\x86_64-w64-mingw32\\lib;Z:\\usr\\lib\\gcc\\x86_64-w64-mingw32\\14-posix"
