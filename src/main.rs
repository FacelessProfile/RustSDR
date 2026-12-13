mod app;
#[cfg(feature = "hardware")]
mod hardware;
mod work;

fn main() -> eframe::Result {
    app::run()
}
