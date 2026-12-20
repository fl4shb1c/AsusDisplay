//! Application daemon state, persisted GUI settings, and 14-page navigation metadata.
pub mod daemon;
pub mod page;
pub mod settings;
pub mod undo;
pub use daemon::DaemonState;
pub use page::{HIDDEN_FEATURES, Page, PageScope, page_of, section_of};
pub use settings::GuiSettings;
