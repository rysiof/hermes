//! The macros for statistics, which work with or without `CONFIG_TELEMETRY`. Without it they
//! compile to nothing, though what they name still has to exist.

/// Declares a group of statistics, as a module of statics:
///
/// ```ignore
/// hermes::stats_group!(NET, "net", {
///     rx_packets: counter,
///     queue_depth: gauge,
/// });
///
/// hermes::stat_inc!(NET::rx_packets);
/// hermes::stat_set!(NET::queue_depth, 12);
/// ```
///
/// They appear in the telemetry service as `net.rx_packets` and `net.queue_depth`.
#[macro_export]
macro_rules! stats_group {
    ($group:ident, $name:literal, { $($stat:ident : $kind:ident),* $(,)? }) => {
        #[allow(non_snake_case, non_upper_case_globals, dead_code)]
        mod $group {
            $(pub(super) static $stat: $crate::stats::Stat = $crate::stats::Stat::new();)*

            #[cfg(CONFIG_TELEMETRY)]
            #[used]
            #[unsafe(link_section = "hermes_stats_groups")]
            static GROUP: $crate::stats::Group = $crate::stats::Group {
                name: $name,
                stats: &[$($crate::stats::Entry {
                    name: core::stringify!($stat),
                    kind: $crate::__stat_kind!($kind),
                    stat: &$stat,
                }),*],
            };
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stat_kind {
    (counter) => {
        $crate::stats::Kind::Counter
    };
    (gauge) => {
        $crate::stats::Kind::Gauge
    };
}

/// Adds one to a statistic. Safe from threads and interrupt handlers alike.
#[macro_export]
macro_rules! stat_inc {
    ($stat:path) => {
        $crate::stat_add!($stat, 1)
    };
}

/// Adds to a statistic. Safe from threads and interrupt handlers alike.
#[macro_export]
macro_rules! stat_add {
    ($stat:path, $amount:expr) => {{
        #[cfg(CONFIG_TELEMETRY)]
        $stat.add($amount);
        #[cfg(not(CONFIG_TELEMETRY))]
        let _ = (&$stat, $amount);
    }};
}

/// Sets a gauge. Safe from threads and interrupt handlers alike.
#[macro_export]
macro_rules! stat_set {
    ($stat:path, $value:expr) => {{
        #[cfg(CONFIG_TELEMETRY)]
        $stat.set($value);
        #[cfg(not(CONFIG_TELEMETRY))]
        let _ = (&$stat, $value);
    }};
}
