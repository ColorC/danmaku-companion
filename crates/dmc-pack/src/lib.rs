pub mod claim;
pub mod download;
pub mod error;
pub mod git_source;
pub mod hash;
pub mod known;
pub mod manager;
pub mod mirror;
pub mod publish;
pub mod schema;

pub use claim::{ClaimReport, ClaimedMatch, UnmatchedFile};
pub use download::{FetchOrigin, FileFetchReport};
pub use error::{DistError, DownloadFailure, MirrorAttempt};
pub use known::{KnownSourceEntry, KnownSourcesList, KnownUpdateReport, builtin_known_sources};
pub use manager::{
    AddSourceOptions, INSTALL_RECORD_FILE, InstallOptions, InstallReport, PackManager,
    SourceUpdateResult, default_data_dir,
};
pub use mirror::{ClientConfig, MirrorRule, expand_urls};
pub use publish::{
    DEFAULT_SMALL_FILE_LIMIT_BYTES, GitUploadItem, PublishOptions, PublishOutput,
    ReleaseUploadItem, UploadChecklist, generate_publish_artifacts,
};
pub use schema::{
    BucketManifest, FileTier, InstallStatus, InstalledPackInfo, InstalledPackRecord, ManualMirror,
    PackFileEntry, PackIndexEntry, PackKind, SearchFilter, SearchHit, SourceTransport,
    SubscribedSource,
};
