use std::sync::Arc;

use wasmtime::Result;
use wasmtime::component::{Accessor, HasData, Resource, ResourceTable, ResourceTableError};

pub use self::keyvalue_ttl::store::KeyResponse;

pub use self::generated::nero::*;

mod generated {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "nero:keyvalue-ttl/imports",
        imports: { default: tracing | trappable },
        with: {
            "nero:keyvalue-ttl/store.bucket": crate::OpenBucket,
        },
        trappable_error_type: {
            "nero:keyvalue-ttl/store.error" => crate::Error,
        },
    });
}

#[derive(Debug)]
pub enum Error {
    NoSuchBucket,
    AccessDenied,
    StorageLimitExceeded,
    Other(String),
}

impl From<ResourceTableError> for Error {
    fn from(err: ResourceTableError) -> Self {
        Self::Other(err.to_string())
    }
}

#[async_trait::async_trait]
pub trait Store: Send + Sync {
    async fn open(&self, identifier: &str) -> Result<Arc<dyn Bucket>, Error>;
}

#[async_trait::async_trait]
pub trait Bucket: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, Error>;

    async fn set(&self, key: &str, value: Vec<u8>, ttl_ms: Option<u32>) -> Result<(), Error>;

    async fn delete(&self, key: &str) -> Result<(), Error>;

    async fn exists(&self, key: &str) -> Result<bool, Error>;

    async fn list_keys(&self, cursor: Option<&str>) -> Result<KeyResponse, Error>;
}

pub struct KeyValueTTLCtx {
    store: Arc<dyn Store>,
}

impl KeyValueTTLCtx {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }
}

#[doc(hidden)]
pub struct OpenBucket(Arc<dyn Bucket>);

pub struct KeyValueTTL<'a> {
    ctx: &'a KeyValueTTLCtx,
    table: &'a mut ResourceTable,
}

impl<'a> KeyValueTTL<'a> {
    pub fn new(ctx: &'a KeyValueTTLCtx, table: &'a mut ResourceTable) -> Self {
        Self { ctx, table }
    }
}

impl keyvalue_ttl::store::Host for KeyValueTTL<'_> {
    fn convert_error(&mut self, err: Error) -> Result<keyvalue_ttl::store::Error> {
        Ok(match err {
            Error::NoSuchBucket => keyvalue_ttl::store::Error::NoSuchBucket,
            Error::AccessDenied => keyvalue_ttl::store::Error::AccessDenied,
            Error::StorageLimitExceeded => keyvalue_ttl::store::Error::StorageLimitExceeded,
            Error::Other(msg) => keyvalue_ttl::store::Error::Other(msg),
        })
    }
}

impl<U> keyvalue_ttl::store::HostWithStore<U> for HasKeyValueTTL {
    async fn open(
        store: &Accessor<U, Self>,
        identifier: String,
    ) -> Result<Resource<OpenBucket>, Error> {
        let store_impl = store.with(|mut view| Arc::clone(&view.get().ctx.store));
        let bucket = store_impl.open(&identifier).await?;
        store.with(|mut view| Ok(view.get().table.push(OpenBucket(bucket))?))
    }
}

impl keyvalue_ttl::store::HostBucket for KeyValueTTL<'_> {
    fn drop(&mut self, bucket: Resource<OpenBucket>) -> wasmtime::Result<()> {
        self.table.delete(bucket)?;
        Ok(())
    }
}

impl<U> keyvalue_ttl::store::HostBucketWithStore<U> for HasKeyValueTTL {
    async fn get(
        store: &Accessor<U, Self>,
        bucket: Resource<OpenBucket>,
        key: String,
    ) -> Result<Option<Vec<u8>>, Error> {
        let bucket =
            store.with(|mut view| Ok::<_, Error>(Arc::clone(&view.get().table.get(&bucket)?.0)))?;
        bucket.get(&key).await
    }

    async fn set(
        store: &Accessor<U, Self>,
        bucket: Resource<OpenBucket>,
        key: String,
        value: Vec<u8>,
        ttl_ms: Option<u32>,
    ) -> Result<(), Error> {
        let bucket =
            store.with(|mut view| Ok::<_, Error>(Arc::clone(&view.get().table.get(&bucket)?.0)))?;
        bucket.set(&key, value, ttl_ms).await
    }

    async fn delete(
        store: &Accessor<U, Self>,
        bucket: Resource<OpenBucket>,
        key: String,
    ) -> Result<(), Error> {
        let bucket =
            store.with(|mut view| Ok::<_, Error>(Arc::clone(&view.get().table.get(&bucket)?.0)))?;
        bucket.delete(&key).await
    }

    async fn exists(
        store: &Accessor<U, Self>,
        bucket: Resource<OpenBucket>,
        key: String,
    ) -> Result<bool, Error> {
        let bucket =
            store.with(|mut view| Ok::<_, Error>(Arc::clone(&view.get().table.get(&bucket)?.0)))?;
        bucket.exists(&key).await
    }

    async fn list_keys(
        store: &Accessor<U, Self>,
        bucket: Resource<OpenBucket>,
        cursor: Option<String>,
    ) -> Result<KeyResponse, Error> {
        let bucket =
            store.with(|mut view| Ok::<_, Error>(Arc::clone(&view.get().table.get(&bucket)?.0)))?;
        bucket.list_keys(cursor.as_deref()).await
    }
}

pub trait KeyValueTTLView {
    fn keyvalue_ttl(&mut self) -> KeyValueTTL<'_>;
}

pub fn add_to_linker<T: KeyValueTTLView + Send + 'static>(
    l: &mut wasmtime::component::Linker<T>,
) -> Result<()> {
    keyvalue_ttl::store::add_to_linker::<T, HasKeyValueTTL>(l, T::keyvalue_ttl)
}

pub struct HasKeyValueTTL;
impl HasData for HasKeyValueTTL {
    type Data<'a> = KeyValueTTL<'a>;
}
