rootdir := ''
prefix := '/usr'
appid := 'io.github.rtm91.WirelessApplet'
bin := 'cosmic-applet-wireless'
target := 'release'

bindir := rootdir + prefix / 'bin'
sharedir := rootdir + prefix / 'share'
icondir := sharedir / 'icons' / 'hicolor' / 'scalable' / 'status'
metainfodir := sharedir / 'metainfo'

default: build

# Compiles with the release profile
build:
    cargo build --release

# Compiles with the debug profile
build-debug:
    cargo build

# Installs the already-built binary into the system prefix (needs root).
# Build as your own user first: cargo is not run here, so `sudo just install`
# never executes anything out of a caller-writable checkout.
install:
    install -Dm0755 target/{{target}}/{{bin}} {{bindir}}/{{bin}}
    install -Dm0644 data/{{appid}}.desktop {{sharedir}}/applications/{{appid}}.desktop
    install -Dm0644 data/{{appid}}.metainfo.xml {{metainfodir}}/{{appid}}.metainfo.xml
    install -Dm0644 data/icons/scalable/status/{{appid}}-symbolic.svg {{icondir}}/{{appid}}-symbolic.svg

# Installs into the user's home, no root needed
install-user: build
    install -Dm0755 target/{{target}}/{{bin}} ~/.local/bin/{{bin}}
    install -Dm0644 data/{{appid}}.desktop ~/.local/share/applications/{{appid}}.desktop
    install -Dm0644 data/{{appid}}.metainfo.xml ~/.local/share/metainfo/{{appid}}.metainfo.xml
    install -Dm0644 data/icons/scalable/status/{{appid}}-symbolic.svg ~/.local/share/icons/hicolor/scalable/status/{{appid}}-symbolic.svg

uninstall:
    rm -f {{bindir}}/{{bin}}
    rm -f {{sharedir}}/applications/{{appid}}.desktop
    rm -f {{metainfodir}}/{{appid}}.metainfo.xml
    rm -f {{icondir}}/{{appid}}-symbolic.svg

uninstall-user:
    rm -f ~/.local/bin/{{bin}}
    rm -f ~/.local/share/applications/{{appid}}.desktop
    rm -f ~/.local/share/metainfo/{{appid}}.metainfo.xml
    rm -f ~/.local/share/icons/hicolor/scalable/status/{{appid}}-symbolic.svg

# Runs the applet outside the panel for quick iteration
run:
    cargo run

# Checks the desktop entry and the metainfo against their specs
validate:
    desktop-file-validate data/{{appid}}.desktop
    appstreamcli validate --no-net data/{{appid}}.metainfo.xml

check:
    cargo clippy --all-targets -- -W clippy::all

# Runs the unit tests. The live-hardware smoke tests stay ignored: `just test
# -- --ignored` runs those too.
test:
    cargo test --locked

# Checks the dependency tree against the RustSec database. Needs cargo-audit
# installed; there is no lockfile checksum for the libcosmic git dependency, so
# this is the only way to hear about an advisory against it.
audit:
    cargo audit --deny warnings

fmt:
    cargo fmt
