pub mod fx;
pub mod keys;
pub mod platform;
pub mod store;
pub mod surface;
pub mod tab;

pub enum AppEvent {
    Input(crossterm::event::Event),
    InputClosed,
    NewTab,
    Output(u64, Vec<u8>),
    Exited(u64),
    Title(u64, String),
    Bell,
    Clipboard(String),
    ColorScheme(bool),
}
