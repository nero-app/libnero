use std::{str::FromStr, sync::LazyLock};

use self::nero::extension::types::{
    Episode, EpisodesPage, Filter, FilterCategory, RelatedSeries, RelatedSeriesPage, RelationType,
    SearchFilter, Series, SeriesPage, Titles, Video,
};

use anyhow::Result;
use http_body_util::BodyExt;
use magnet_uri::MagnetURI;
use semver::Version;
use wasmtime::{
    Engine,
    component::{Linker, Resource, bindgen},
};
use wasmtime_wasi_http::{WasiHttpView, p3::Request as HostRequest};

use crate::{
    TryIntoWithStore,
    extension::{ExtensionCtx, WasmState},
    wit::{TryFromWithStore, since_v0_1_0_draft::nero::extension::types::MediaResource},
};

use discover::exports::nero::extension::discover::{Collection, Section, Spotlight};
use tracker::exports::nero::extension::tracker::{EntriesPage, Entry, EntryDetails, WatchStatus};

pub(super) type Tracker = tracker::exports::nero::extension::tracker::Guest;
pub(super) type TrackerIndices = tracker::exports::nero::extension::tracker::GuestIndices;
pub(super) type Discover = discover::exports::nero::extension::discover::Guest;
pub(super) type DiscoverIndices = discover::exports::nero::extension::discover::GuestIndices;

pub(crate) static VERSION: LazyLock<Version> =
    LazyLock::new(|| Version::parse("0.1.0-draft-2026-12-06").expect("invalid version"));

bindgen!({
    path: "./wit/v0.1.0-draft",
    world: "nero:extension/extension",
    imports: { default: trappable },
    exports: { default: store | tracing },
    with: {
        "wasi:http/types.request": wasmtime_wasi_http::p3::Request,
    },
});

mod tracker {
    use wasmtime::component::bindgen;

    bindgen!({
        path: "./wit/v0.1.0-draft",
        interfaces: "export nero:extension/tracker@0.1.0-draft-2026-12-06;",
        exports: { default: store | tracing },
        with: {
            "nero:extension/types@0.1.0-draft-2026-12-06": super::nero::extension::types,
        },
    });
}

mod discover {
    use wasmtime::component::bindgen;

    bindgen!({
        path: "./wit/v0.1.0-draft",
        interfaces: "export nero:extension/discover@0.1.0-draft-2026-12-06;",
        exports: { default: store | tracing },
        with: {
            "nero:extension/types@0.1.0-draft-2026-12-06": super::nero::extension::types,
        },
    });
}

pub(crate) fn linker(engine: &Engine, ctx: &ExtensionCtx) -> Result<Linker<WasmState>> {
    let mut linker = Linker::<WasmState>::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    nero_wasi_logging::add_to_linker(&mut linker)?;
    if ctx.keyvalue.is_some() {
        nero_keyvalue_ttl::add_to_linker(&mut linker)?;
    }
    if ctx.portal.is_some() {
        nero_portal::add_to_linker(&mut linker)?;
    }

    Ok(linker)
}

impl From<Filter> for crate::types::Filter {
    fn from(filter: Filter) -> Self {
        crate::types::Filter {
            id: filter.id,
            display_name: filter.display_name,
        }
    }
}

impl From<FilterCategory> for crate::types::FilterCategory {
    fn from(filter_category: FilterCategory) -> Self {
        crate::types::FilterCategory {
            id: filter_category.id,
            display_name: filter_category.display_name,
            filters: filter_category
                .filters
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

impl From<crate::types::SearchFilter> for SearchFilter {
    fn from(search_filter: crate::types::SearchFilter) -> Self {
        SearchFilter {
            id: search_filter.id,
            values: search_filter.values,
        }
    }
}

impl TryFromWithStore<SeriesPage> for crate::types::SeriesPage {
    async fn try_from_with_store(
        page: SeriesPage,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        let mut items = Vec::new();
        for series in page.series {
            items.push(series.try_into_with_store(store).await?);
        }
        Ok(crate::types::SeriesPage {
            items,
            cursor: page.cursor,
        })
    }
}

impl From<Titles> for crate::types::Titles {
    fn from(titles: Titles) -> Self {
        crate::types::Titles {
            canonical: titles.canonical,
            original: titles.original,
            romanized: titles.romanized,
            localized: titles.localized,
            alternatives: titles.alternatives,
        }
    }
}

impl From<RelationType> for crate::types::RelationType {
    fn from(relation: RelationType) -> Self {
        match relation {
            RelationType::Sequel => crate::types::RelationType::Sequel,
            RelationType::Prequel => crate::types::RelationType::Prequel,
            RelationType::SideStory => crate::types::RelationType::SideStory,
            RelationType::ParentStory => crate::types::RelationType::ParentStory,
            RelationType::Summary => crate::types::RelationType::Summary,
            RelationType::Alternative => crate::types::RelationType::Alternative,
            RelationType::SpinOff => crate::types::RelationType::SpinOff,
            RelationType::Adaptation => crate::types::RelationType::Adaptation,
            RelationType::Character => crate::types::RelationType::Character,
            RelationType::Other => crate::types::RelationType::Other,
        }
    }
}

impl TryFromWithStore<RelatedSeries> for crate::types::RelatedSeries {
    async fn try_from_with_store(
        related: RelatedSeries,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        Ok(crate::types::RelatedSeries {
            series: related.series.try_into_with_store(store).await?,
            relation: related.relation.map(Into::into),
        })
    }
}

impl TryFromWithStore<RelatedSeriesPage> for crate::types::RelatedSeriesPage {
    async fn try_from_with_store(
        page: RelatedSeriesPage,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        let mut items = Vec::new();
        for related in page.series {
            items.push(related.try_into_with_store(store).await?);
        }
        Ok(crate::types::RelatedSeriesPage {
            items,
            cursor: page.cursor,
        })
    }
}

async fn try_optional_media_resource(
    resource: Option<MediaResource>,
    store: &wasmtime::component::Accessor<WasmState>,
) -> Option<crate::types::MediaResource> {
    let mr = resource?;
    match mr.try_into_with_store(store).await {
        Ok(converted) => Some(converted),
        Err(error) => {
            tracing::warn!(%error, "ignoring invalid media resource from extension");
            None
        }
    }
}

impl TryFromWithStore<Spotlight> for crate::types::Spotlight {
    async fn try_from_with_store(
        spotlight: Spotlight,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        Ok(crate::types::Spotlight {
            series: spotlight.series.try_into_with_store(store).await?,
            media_resource: try_optional_media_resource(spotlight.media_resource, store).await,
        })
    }
}

impl From<Collection> for crate::types::Collection {
    fn from(collection: Collection) -> Self {
        crate::types::Collection {
            id: collection.id,
            title: collection.title,
        }
    }
}

impl TryFromWithStore<Section> for crate::types::Section {
    async fn try_from_with_store(
        section: Section,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        match section {
            Section::Featured(series) => {
                let mut items = Vec::with_capacity(series.len());
                for item in series {
                    items.push(item.try_into_with_store(store).await?);
                }
                Ok(crate::types::Section::Featured(items))
            }
            Section::Spotlight(spotlight) => Ok(crate::types::Section::Spotlight(
                spotlight.try_into_with_store(store).await?,
            )),
            Section::Collection(collection) => {
                Ok(crate::types::Section::Collection(collection.into()))
            }
        }
    }
}

impl TryFromWithStore<Series> for crate::types::Series {
    async fn try_from_with_store(
        series: Series,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        Ok(crate::types::Series {
            id: series.id,
            titles: series.titles.into(),
            poster_resource: try_optional_media_resource(series.poster_resource, store).await,
            synopsis: series.synopsis,
            r#type: series.type_,
        })
    }
}

impl TryFromWithStore<EpisodesPage> for crate::types::EpisodesPage {
    async fn try_from_with_store(
        page: EpisodesPage,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        let mut items = Vec::new();
        for episode in page.episodes {
            items.push(episode.try_into_with_store(store).await?);
        }
        Ok(crate::types::EpisodesPage {
            items,
            cursor: page.cursor,
        })
    }
}

impl TryFromWithStore<Episode> for crate::types::Episode {
    async fn try_from_with_store(
        episode: Episode,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        Ok(crate::types::Episode {
            id: episode.id,
            number: episode.number,
            title: episode.title,
            thumbnail_resource: try_optional_media_resource(episode.thumbnail_resource, store)
                .await,
            description: episode.description,
        })
    }
}

impl TryFromWithStore<Video> for crate::types::Video {
    async fn try_from_with_store(
        video: Video,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        Ok(crate::types::Video {
            media_resource: video.media_resource.try_into_with_store(store).await?,
            server: video.server,
            resolution: video.resolution,
        })
    }
}

impl TryFromWithStore<Resource<HostRequest>> for HostRequest {
    async fn try_from_with_store(
        resource: Resource<HostRequest>,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        let request = store.with(|mut store| store.data_mut().http().table.delete(resource))?;
        Ok(request)
    }
}

impl TryFromWithStore<MediaResource> for crate::types::MediaResource {
    async fn try_from_with_store(
        media_resource: MediaResource,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> Result<Self> {
        match media_resource {
            MediaResource::HttpRequest(resource) => {
                let host_request: HostRequest = resource.try_into_with_store(store).await?;
                let (req, _options) = store
                    .with(|mut store| host_request.into_http(&mut store, std::future::ready(Ok(()))))
                    .map_err(|e| anyhow::anyhow!("Failed to convert HTTP request: {e:?}"))?;
                let (parts, body) = req.into_parts();
                let bytes = body.collect().await?.to_bytes();
                let body = if bytes.is_empty() { None } else { Some(bytes) };
                let request = http::Request::from_parts(parts, body);
                Ok(crate::types::MediaResource::HttpRequest(Box::new(request)))
            }
            MediaResource::MagnetUri(uri) => {
                MagnetURI::from_str(&uri)
                    .map_err(|e| anyhow::anyhow!("Failed to parse magnet URI: {:?}", e))?;
                Ok(crate::types::MediaResource::MagnetUri(uri))
            }
        }
    }
}

impl From<crate::types::WatchStatus> for WatchStatus {
    fn from(status: crate::types::WatchStatus) -> Self {
        match status {
            crate::types::WatchStatus::Watching => Self::Watching,
            crate::types::WatchStatus::Completed => Self::Completed,
            crate::types::WatchStatus::OnHold => Self::OnHold,
            crate::types::WatchStatus::Dropped => Self::Dropped,
            crate::types::WatchStatus::PlanToWatch => Self::PlanToWatch,
        }
    }
}

impl From<WatchStatus> for crate::types::WatchStatus {
    fn from(status: WatchStatus) -> Self {
        match status {
            WatchStatus::Watching => Self::Watching,
            WatchStatus::Completed => Self::Completed,
            WatchStatus::OnHold => Self::OnHold,
            WatchStatus::Dropped => Self::Dropped,
            WatchStatus::PlanToWatch => Self::PlanToWatch,
        }
    }
}

impl From<crate::types::EntryDetails> for EntryDetails {
    fn from(details: crate::types::EntryDetails) -> Self {
        Self {
            progress: details.progress,
            score: details.score,
            repeat_count: details.repeat_count,
            notes: details.notes,
        }
    }
}

impl From<EntryDetails> for crate::types::EntryDetails {
    fn from(details: EntryDetails) -> Self {
        Self {
            progress: details.progress,
            score: details.score,
            repeat_count: details.repeat_count,
            notes: details.notes,
        }
    }
}

impl TryFromWithStore<Entry> for crate::types::Entry {
    async fn try_from_with_store(
        entry: Entry,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            series: entry.series.try_into_with_store(store).await?,
            status: entry.status.into(),
            details: entry.details.into(),
        })
    }
}

impl TryFromWithStore<EntriesPage> for crate::types::EntriesPage {
    async fn try_from_with_store(
        page: EntriesPage,
        store: &wasmtime::component::Accessor<WasmState>,
    ) -> anyhow::Result<Self> {
        let mut items = Vec::with_capacity(page.entries.len());
        for entry in page.entries {
            items.push(entry.try_into_with_store(store).await?);
        }
        Ok(Self {
            items,
            cursor: page.cursor,
        })
    }
}
