use std::thread::JoinHandle;

pub(crate) fn spawn<F, T>(name: &str, f: F) -> std::io::Result<JoinHandle<Result<T, u32>>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    pengvin_win32::thread::spawn_title_thread(name, 0, f)
}
