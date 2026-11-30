fn main() -> std::io::Result<()> {
    // This binary's one spawner, as `control` builds its own in `cli::run`.
    let spawner = control_effect::spawn::Spawner::new(std::sync::Arc::new(control_effect::threads::Threads));
    control_tui::terminal::run(&spawner)
}
