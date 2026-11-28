pub mod credentials;
pub mod database;
mod discord_client;
pub mod game_icons;
pub mod process;
pub mod quest_artwork;
pub mod quests;
pub mod scheduler;
pub mod session;
pub mod updates;

pub const APP_NAME: &str = "DISCORD QUEST COMPLETER";
pub const VERSION: &str = env!("DQC_APP_VERSION");
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
