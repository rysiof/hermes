//! The logging macros, which exist with or without `CONFIG_LOG` so that callers don't have to care.
//!
//! The choices here are `cfg` in the expansion, which is judged in the crate calling: an image and
//! the kernel see the same configuration. Without a proc macro there's no parsing a format string
//! into something else, but `macro_rules!` and const functions go a long way: a call's dictionary
//! entry and number are constants, so the code that logs holds neither text nor relocations.

/// Declares this Rust module's log module, by name and the most verbose level it can use, which
/// is also what it starts at. Goes before any logging macro, at the top of a module:
/// `log_module!(sensor, Info);`. Levels are `Off`, `Error`, `Warn`, `Info` and `Debug`.
#[macro_export]
macro_rules! log_module {
    ($name:ident, $level:ident) => {
        #[cfg(CONFIG_LOG)]
        const __HERMES_LOG_CEILING: u8 = $crate::log::Threshold::$level as u8;
        #[cfg(CONFIG_LOG)]
        const __HERMES_LOG_NAME: &str = core::stringify!($name);
        #[cfg(CONFIG_LOG)]
        const __HERMES_LOG_ID: u16 = $crate::log::module_id(__HERMES_LOG_NAME);
        #[cfg(CONFIG_LOG)]
        static __HERMES_LOG_MODULE: $crate::log::Module =
            $crate::log::Module::new(__HERMES_LOG_NAME, __HERMES_LOG_CEILING);
        #[cfg(CONFIG_LOG)]
        const _: () = {
            #[used]
            #[unsafe(link_section = "hermes_log_modules")]
            static RECORD: &$crate::log::Module = &__HERMES_LOG_MODULE;
        };
    };
}

/// Logs an error. See [`log_info!`].
#[macro_export]
macro_rules! log_error {
    ($($body:tt)*) => { $crate::__log_at!(Error, $($body)*) };
}

/// Logs a warning. See [`log_info!`].
#[macro_export]
macro_rules! log_warn {
    ($($body:tt)*) => { $crate::__log_at!(Warn, $($body)*) };
}

/// Logs a message, as `println!` would format it. Safe from threads and interrupt handlers alike,
/// and doesn't block. Its arguments are only evaluated if the message passes the filters. With
/// `CONFIG_LOG_DICTIONARY_SUPPORT` the arguments and format must be as `kcore::log::format` says.
#[macro_export]
macro_rules! log_info {
    ($($body:tt)*) => { $crate::__log_at!(Info, $($body)*) };
}

/// Logs something only of interest when debugging. See [`log_info!`].
#[macro_export]
macro_rules! log_debug {
    ($($body:tt)*) => { $crate::__log_at!(Debug, $($body)*) };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_at {
    ($level:ident, $($body:tt)*) => {{
        // Still type-checked when compiled out, and it's what uses the arguments then.
        #[cfg(not(CONFIG_LOG))]
        if false {
            let _ = core::format_args!($($body)*);
        }
        #[cfg(all(CONFIG_LOG, not(CONFIG_LOG_DICTIONARY_SUPPORT)))]
        {
            const COMPILED_IN: bool = $crate::log::compiled_in($crate::log::Level::$level, __HERMES_LOG_CEILING);
            if COMPILED_IN && __HERMES_LOG_MODULE.passes($crate::log::Level::$level) {
                $crate::log::log_text(&__HERMES_LOG_MODULE, $crate::log::Level::$level, core::format_args!($($body)*));
            }
        }
        #[cfg(all(CONFIG_LOG, CONFIG_LOG_DICTIONARY_SUPPORT))]
        $crate::__log_dictionary!($level, $($body)*);
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_dictionary {
    ($level:ident, $format:literal $(, $arg:expr)* $(,)?) => {{
        const COMPILED_IN: bool = $crate::log::compiled_in($crate::log::Level::$level, __HERMES_LOG_CEILING);
        const FORMAT: &str = $format;
        const ARGUMENTS: usize = <[()]>::len(&[$($crate::__log_unit!($arg)),*]);
        const _: () = $crate::log::check_format(FORMAT, ARGUMENTS);
        const SITE: u32 = $crate::log::site_id(__HERMES_LOG_NAME, core::file!(), core::line!(), FORMAT);
        const LEN: usize = if COMPILED_IN {
            $crate::log::entry_len(__HERMES_LOG_NAME, core::file!(), FORMAT)
        } else {
            0
        };
        // Empty when compiled out, as a static is there whether anything uses it or not.
        #[used]
        #[unsafe(link_section = "hermes_log_dict")]
        static ENTRY: [u8; LEN] = $crate::log::entry::<LEN>(
            SITE,
            $crate::log::Level::$level,
            core::line!(),
            __HERMES_LOG_NAME,
            core::file!(),
            FORMAT,
        );
        if COMPILED_IN && __HERMES_LOG_MODULE.passes($crate::log::Level::$level) {
            $crate::log::log_dictionary(
                $crate::log::Level::$level,
                __HERMES_LOG_ID,
                SITE,
                &[$($crate::log::ToArg::to_arg(&$arg)),*],
            );
        }
        // The compiler checks what it can of the format against the arguments, but never runs it.
        if false {
            let _ = core::format_args!($format $(, $arg)*);
        }
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_unit {
    ($arg:expr) => {
        ()
    };
}
