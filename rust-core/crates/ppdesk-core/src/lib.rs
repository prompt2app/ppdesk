//! PP远程核心：配置存储、日志、会话状态机、AppState 与运行时。

pub mod app;
pub mod filelog;
pub mod i18n;
pub mod runtime;
pub mod session;
pub mod store;
pub mod update;
pub mod vault;

pub use app::{platform_name, AppCore, AppInfo};
pub use ppdesk_auth as auth;
pub use runtime::{Core, CoreConfig, Ui};
pub use session::{Effect, SessionManager, Timer};
