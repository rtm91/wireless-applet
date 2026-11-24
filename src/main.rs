// SPDX-License-Identifier: GPL-3.0-only
// Copyright 2026 Artem Wittermann

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> cosmic::iced::Result {
    // A panel applet is launched by the panel, with no terminal and usually no
    // RUST_LOG. The env filter's default directive is ERROR, which would
    // silence every warning below it: the udev monitor failing to start, BlueZ
    // being unreachable, the locale not loading. Keep those visible, and let
    // RUST_LOG override when someone is actually debugging.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("warn,cosmic_applet_wireless=info")
    });

    tracing_subscriber::fmt().with_env_filter(filter).init();

    let _ = tracing_log::LogTracer::init();

    tracing::info!("Starting wireless applet with version {VERSION}");

    cosmic_applet_wireless::run()
}
