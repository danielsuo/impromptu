//! Handle- and [`WatchFilter`]-filtered push pubsub fanout (re-exported from `impromptu_core::state`).

pub use impromptu_core::state::{
    collect_event_handles_isolated, event_matches_handles, event_matches_handles_isolated,
    notify_events, PublishHub, StoreNotification, StoreSubscription, WatchFilter,
    MAX_WATCH_FILTER_ENTRIES, MAX_WATCH_FILTER_ENTRY_LEN,
};
