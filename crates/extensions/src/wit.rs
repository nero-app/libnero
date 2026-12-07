use anyhow::{Result, anyhow};
use wasmtime::{Engine, Store, component::Accessor};

use crate::{
    extension::WasmState,
    types::{
        EntriesPage, Entry, EntryDetails, EpisodesPage, FilterCategory, RelatedSeriesPage,
        SearchFilter, Section, Series, SeriesPage, Video, WatchStatus,
    },
};

pub(super) mod since_v0_1_0_draft;

pub(super) trait TryFromWithStore<T>: Sized {
    async fn try_from_with_store(value: T, store: &Accessor<WasmState>) -> Result<Self>;
}

pub(super) trait TryIntoWithStore<T> {
    async fn try_into_with_store(self, store: &Accessor<WasmState>) -> Result<T>;
}

impl<T, U> TryIntoWithStore<U> for T
where
    U: TryFromWithStore<T>,
{
    async fn try_into_with_store(self, store: &Accessor<WasmState>) -> Result<U> {
        U::try_from_with_store(self, store).await
    }
}

#[allow(non_camel_case_types)]
pub(super) enum ExtensionPre {
    V0_1_0_DRAFT(since_v0_1_0_draft::ExtensionPre<WasmState>),
}

impl ExtensionPre {
    pub(super) fn engine(&self) -> &Engine {
        match self {
            ExtensionPre::V0_1_0_DRAFT(extension_pre) => extension_pre.engine(),
        }
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) async fn instantiate(&self, store: &mut Store<WasmState>) -> Result<Extension> {
        tracing::trace!("instantiating component");
        match self {
            ExtensionPre::V0_1_0_DRAFT(pre) => {
                let instance = pre.instance_pre().instantiate_async(&mut *store).await?;
                let extension = since_v0_1_0_draft::ExtensionIndices::new(pre.instance_pre())?
                    .load(&mut *store, &instance)?;
                let tracker = since_v0_1_0_draft::TrackerIndices::new(pre.instance_pre())
                    .ok()
                    .map(|indices| indices.load(&mut *store, &instance))
                    .transpose()?;
                let discover = since_v0_1_0_draft::DiscoverIndices::new(pre.instance_pre())
                    .ok()
                    .map(|indices| indices.load(&mut *store, &instance))
                    .transpose()?;
                Ok(Extension::V0_1_0_DRAFT(extension, tracker, discover))
            }
        }
    }

    pub(super) fn supports_tracker(&self) -> bool {
        match self {
            ExtensionPre::V0_1_0_DRAFT(pre) => {
                since_v0_1_0_draft::TrackerIndices::new(pre.instance_pre()).is_ok()
            }
        }
    }

    pub(super) fn supports_discover(&self) -> bool {
        match self {
            ExtensionPre::V0_1_0_DRAFT(pre) => {
                since_v0_1_0_draft::DiscoverIndices::new(pre.instance_pre()).is_ok()
            }
        }
    }
}

#[allow(non_camel_case_types)]
pub(super) enum Extension {
    V0_1_0_DRAFT(
        since_v0_1_0_draft::Extension,
        Option<since_v0_1_0_draft::Tracker>,
        Option<since_v0_1_0_draft::Discover>,
    ),
}

impl Extension {
    pub(super) async fn filters(
        &self,
        mut store: wasmtime::Store<WasmState>,
    ) -> Result<Vec<FilterCategory>> {
        match self {
            Extension::V0_1_0_DRAFT(extension, _, _) => {
                let res = store
                    .run_concurrent(async |accessor| {
                        extension
                            .nero_extension_extractor()
                            .call_filters(accessor)
                            .await
                    })
                    .await??
                    .map_err(|err| anyhow!("{err}"))?;

                Ok(res.into_iter().map(Into::into).collect())
            }
        }
    }

    pub(super) async fn search(
        &self,
        mut store: wasmtime::Store<WasmState>,
        query: &str,
        cursor: Option<&str>,
        filters: Vec<SearchFilter>,
    ) -> Result<SeriesPage> {
        match self {
            Extension::V0_1_0_DRAFT(extension, _, _) => {
                let filters = filters.into_iter().map(Into::into).collect::<Vec<_>>();
                let query = query.to_owned();
                let cursor = cursor.map(str::to_owned);

                store
                    .run_concurrent(async |accessor| {
                        let res = extension
                            .nero_extension_extractor()
                            .call_search(accessor, query, cursor, filters)
                            .await?
                            .map_err(|err| anyhow!("{err}"))?;

                        res.try_into_with_store(accessor).await
                    })
                    .await?
            }
        }
    }

    pub(super) async fn get_series_info(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
    ) -> Result<Series> {
        match self {
            Extension::V0_1_0_DRAFT(extension, _, _) => {
                let series_id = series_id.to_owned();
                store
                    .run_concurrent(async |accessor| {
                        let res = extension
                            .nero_extension_extractor()
                            .call_get_series_info(accessor, series_id)
                            .await?
                            .map_err(|err| anyhow!("{err}"))?;

                        res.try_into_with_store(accessor).await
                    })
                    .await?
            }
        }
    }

    pub(super) async fn get_related_series(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
        cursor: Option<&str>,
    ) -> Result<RelatedSeriesPage> {
        match self {
            Extension::V0_1_0_DRAFT(extension, _, _) => {
                let series_id = series_id.to_owned();
                let cursor = cursor.map(str::to_owned);
                store
                    .run_concurrent(async |accessor| {
                        let res = extension
                            .nero_extension_extractor()
                            .call_get_related_series(accessor, series_id, cursor)
                            .await?
                            .map_err(|err| anyhow!("{err}"))?;

                        res.try_into_with_store(accessor).await
                    })
                    .await?
            }
        }
    }

    pub(super) async fn get_sections(
        &self,
        mut store: wasmtime::Store<WasmState>,
    ) -> Result<Vec<Section>> {
        match self {
            Extension::V0_1_0_DRAFT(_, _, Some(discover)) => {
                store
                    .run_concurrent(async |accessor| {
                        let sections = discover
                            .call_get_sections(accessor)
                            .await?
                            .map_err(|error| anyhow!("{error}"))?;
                        let mut items = Vec::with_capacity(sections.len());
                        for section in sections {
                            items.push(section.try_into_with_store(accessor).await?);
                        }
                        Ok(items)
                    })
                    .await?
            }
            Extension::V0_1_0_DRAFT(_, _, None) => {
                anyhow::bail!("extension does not export discover")
            }
        }
    }

    pub(super) async fn get_collection(
        &self,
        mut store: wasmtime::Store<WasmState>,
        collection_id: &str,
        cursor: Option<&str>,
    ) -> Result<SeriesPage> {
        match self {
            Extension::V0_1_0_DRAFT(_, _, Some(discover)) => {
                let collection_id = collection_id.to_owned();
                let cursor = cursor.map(str::to_owned);
                store
                    .run_concurrent(async |accessor| {
                        let result = discover
                            .call_get_collection(accessor, collection_id, cursor)
                            .await?
                            .map_err(|error| anyhow!("{error}"))?;
                        result.try_into_with_store(accessor).await
                    })
                    .await?
            }
            Extension::V0_1_0_DRAFT(_, _, None) => {
                anyhow::bail!("extension does not export discover")
            }
        }
    }

    pub(super) async fn get_series_episodes(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
        cursor: Option<&str>,
    ) -> Result<EpisodesPage> {
        match self {
            Extension::V0_1_0_DRAFT(extension, _, _) => {
                let series_id = series_id.to_owned();
                let cursor = cursor.map(str::to_owned);
                store
                    .run_concurrent(async |accessor| {
                        let res = extension
                            .nero_extension_extractor()
                            .call_get_series_episodes(accessor, series_id, cursor)
                            .await?
                            .map_err(|err| anyhow!("{err}"))?;

                        res.try_into_with_store(accessor).await
                    })
                    .await?
            }
        }
    }

    pub(super) async fn get_series_videos(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
        episode_id: &str,
    ) -> Result<Vec<Video>> {
        match self {
            Extension::V0_1_0_DRAFT(extension, _, _) => {
                let series_id = series_id.to_owned();
                let episode_id = episode_id.to_owned();
                store
                    .run_concurrent(async |accessor| {
                        let res = extension
                            .nero_extension_extractor()
                            .call_get_series_videos(accessor, series_id, episode_id)
                            .await?
                            .map_err(|err| anyhow!("{err}"))?;

                        let mut items = Vec::new();
                        for video in res {
                            match video.try_into_with_store(accessor).await {
                                Ok(video) => items.push(video),
                                Err(error) => {
                                    tracing::warn!(%error, "skipping invalid video from extension");
                                }
                            }
                        }
                        Ok(items)
                    })
                    .await?
            }
        }
    }

    pub(super) async fn list_entries(
        &self,
        mut store: wasmtime::Store<WasmState>,
        status: WatchStatus,
        cursor: Option<&str>,
    ) -> Result<EntriesPage> {
        match self {
            Extension::V0_1_0_DRAFT(_, Some(tracker), _) => {
                let cursor = cursor.map(str::to_owned);
                store
                    .run_concurrent(async |accessor| {
                        let result = tracker
                            .call_list_entries(accessor, status.into(), cursor)
                            .await?
                            .map_err(|error| anyhow!("{error}"))?;
                        result.try_into_with_store(accessor).await
                    })
                    .await?
            }
            Extension::V0_1_0_DRAFT(_, None, _) => {
                anyhow::bail!("extension does not export tracker")
            }
        }
    }

    pub(super) async fn get_entry(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
    ) -> Result<Option<Entry>> {
        match self {
            Extension::V0_1_0_DRAFT(_, Some(tracker), _) => {
                let series_id = series_id.to_owned();
                store
                    .run_concurrent(async |accessor| {
                        let result = tracker
                            .call_get_entry(accessor, series_id)
                            .await?
                            .map_err(|error| anyhow!("{error}"))?;
                        match result {
                            Some(entry) => Ok(Some(entry.try_into_with_store(accessor).await?)),
                            None => Ok(None),
                        }
                    })
                    .await?
            }
            Extension::V0_1_0_DRAFT(_, None, _) => {
                anyhow::bail!("extension does not export tracker")
            }
        }
    }

    pub(super) async fn save_entry(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
        status: WatchStatus,
        details: EntryDetails,
    ) -> Result<Entry> {
        match self {
            Extension::V0_1_0_DRAFT(_, Some(tracker), _) => {
                let series_id = series_id.to_owned();
                store
                    .run_concurrent(async |accessor| {
                        let result = tracker
                            .call_save_entry(accessor, series_id, status.into(), details.into())
                            .await?
                            .map_err(|error| anyhow!("{error}"))?;
                        result.try_into_with_store(accessor).await
                    })
                    .await?
            }
            Extension::V0_1_0_DRAFT(_, None, _) => {
                anyhow::bail!("extension does not export tracker")
            }
        }
    }

    pub(super) async fn remove_entry(
        &self,
        mut store: wasmtime::Store<WasmState>,
        series_id: &str,
    ) -> Result<()> {
        match self {
            Extension::V0_1_0_DRAFT(_, Some(tracker), _) => {
                let series_id = series_id.to_owned();
                store
                    .run_concurrent(async |accessor| {
                        tracker.call_remove_entry(accessor, series_id).await
                    })
                    .await??
                    .map_err(|error| anyhow!("{error}"))
            }
            Extension::V0_1_0_DRAFT(_, None, _) => {
                anyhow::bail!("extension does not export tracker")
            }
        }
    }
}
