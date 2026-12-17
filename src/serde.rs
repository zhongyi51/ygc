use crate::{Gc, Trace};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

impl<'de, T: Deserialize<'de> + Trace> Deserialize<'de> for Gc<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize(deserializer).map(Gc::new)
    }
}

impl<T: Serialize + ?Sized> Serialize for Gc<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        T::serialize(self, serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for crate::GcCell<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        T::deserialize(deserializer).map(crate::GcCell::new)
    }
}

impl<T: Serialize + ?Sized> Serialize for crate::GcCell<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let guard = self.try_borrow().map_err(serde::ser::Error::custom)?;
        guard.serialize(serializer)
    }
}
