use crate::bridge::wait;

#[derive(Debug)]
pub struct OnceLock<T>(tokio::sync::OnceCell<T>);
impl<T> Default for OnceLock<T> {
    fn default() -> Self {
        Self::new()
    }
}
impl<T> OnceLock<T> {
    pub const fn new() -> Self {
        Self(tokio::sync::OnceCell::const_new())
    }
    #[inline]
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }
    #[inline]
    pub fn get_or_init(&self, init: impl FnOnce() -> T) -> &T {
        self.get()
            .unwrap_or_else(|| wait(self.0.get_or_init(|| async { init() })))
    }
    pub fn set(&self, value: T) -> Result<(), T> {
        let mut input = Some(value);
        self.get_or_init(|| input.take().unwrap());
        match input {
            None => Ok(()),
            Some(unused) => Err(unused),
        }
    }
    pub fn get_mut(&mut self) -> Option<&mut T> {
        self.0.get_mut()
    }
    pub fn into_inner(self) -> Option<T> {
        self.0.into_inner()
    }
}
impl<T> From<T> for OnceLock<T> {
    fn from(t: T) -> Self {
        Self(tokio::sync::OnceCell::new_with(Some(t)))
    }
}
