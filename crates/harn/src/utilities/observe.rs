const DEFAULT_FILTER: &str = "harn=info,tower_http=warn,axum=warn";
const DEBUG_FILTER: &str = "harn=debug,tower_http=debug,axum=debug";

/// Choose the tracing filter.
///
/// A non-empty `rust_log` value wins over `debug`.
pub(crate) fn log_filter(debug: bool, rust_log: Option<&str>) -> String {
    if let Some(value) = rust_log.map(str::trim).filter(|value| !value.is_empty()) {
        return value.to_string();
    }
    if debug {
        DEBUG_FILTER.to_string()
    } else {
        DEFAULT_FILTER.to_string()
    }
}

/// Start stderr logging. A second call does nothing.
pub fn init_tracing(debug: bool) {
    let from_env = std::env::var("RUST_LOG").ok();
    let selected = log_filter(debug, from_env.as_deref());
    let filter = match tracing_subscriber::EnvFilter::try_new(&selected) {
        Ok(filter) => filter,
        Err(_) => match tracing_subscriber::EnvFilter::try_new(log_filter(debug, None)) {
            Ok(filter) => filter,
            Err(_) => return,
        },
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::{DEBUG_FILTER, DEFAULT_FILTER, log_filter};

    #[test]
    fn default_filter_is_info() {
        assert_eq!(log_filter(false, None), DEFAULT_FILTER);
        assert_eq!(log_filter(false, Some("  ")), DEFAULT_FILTER);
    }

    #[test]
    fn debug_flag_raises_the_filter() {
        assert_eq!(log_filter(true, None), DEBUG_FILTER);
    }

    #[test]
    fn rust_log_overrides_the_flag() {
        assert_eq!(log_filter(false, Some("harn=trace")), "harn=trace");
        assert_eq!(log_filter(true, Some(" harn=trace ")), "harn=trace");
    }

    #[test]
    fn built_in_filters_parse() {
        for filter in [log_filter(false, None), log_filter(true, None)] {
            if tracing_subscriber::EnvFilter::try_new(&filter).is_err() {
                panic!("filter did not parse: {filter}");
            }
        }
    }
}
