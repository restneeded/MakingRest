//! A real server for tests. `RESTMEMORY_DATABASE_URL` names a database whose user may create
//! schemas, such as `postgres://user:password@localhost/test`. Every test makes a schema of its
//! own and drops it. Without the variable they are skipped, but a server that is named and
//! cannot be reached is a failure.

// Not every test file uses all of it.
#![allow(dead_code)]

use makingrest_restmemory::{ArtifactBackend, PostgresBackend, RestMemory, SnapshotSource};
use postgres::{Client, Config, NoTls};
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const URL: &str = "RESTMEMORY_DATABASE_URL";

pub struct Database {
    config: Config,
    schema: String,
}

impl Database {
    /// An empty schema, or `None` when no database is configured.
    pub fn empty(test: &str) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let url = std::env::var(URL).unwrap_or_default();
        if url.is_empty() {
            // Not with `eprintln!`, which is hidden when the test passes.
            let message = format!("SKIPPED {test}: {URL} is not set, no PostgreSQL was tested\n");
            std::io::stderr().write_all(message.as_bytes()).unwrap();
            return None;
        }
        let mut config: Config = url.parse().expect("RESTMEMORY_DATABASE_URL is not valid");
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let schema = format!(
            "restmemory_test_{}_{}_{}",
            std::process::id(),
            time.as_millis(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        config.connect_timeout(Duration::from_secs(10));
        config.application_name(&schema);
        // A test that would wait for a lock forever fails instead.
        config.options(&format!("-c search_path={schema} -c lock_timeout=30s"));
        let database = Self { config, schema };
        let create = format!("CREATE SCHEMA {}", database.schema);
        database.connect().batch_execute(&create).unwrap();
        Some(database)
    }

    pub fn migrated(test: &str) -> Option<Self> {
        let database = Self::empty(test)?;
        PostgresBackend::migrate(&mut database.connect()).unwrap();
        Some(database)
    }

    pub fn connect(&self) -> Client {
        let client = self.config.connect(NoTls);
        client.expect("the server of RESTMEMORY_DATABASE_URL cannot be used")
    }

    pub fn config(&self) -> Config {
        self.config.clone()
    }

    /// The URL of the server with the schema of this test, for another process.
    pub fn url(&self) -> String {
        let url = std::env::var(URL).unwrap();
        let separator = if url.contains('?') { '&' } else { '?' };
        let schema = &self.schema;
        format!("{url}{separator}options=-c%20search_path%3D{schema}")
    }

    pub fn backend(&self) -> PostgresBackend {
        PostgresBackend::new(self.connect())
    }

    /// With a connection of its own, as another process would have.
    pub fn open(&self) -> RestMemory<PostgresBackend> {
        RestMemory::new(self.backend())
    }

    /// All heads and retractions, and a version that counts everything that is stored.
    pub fn stored(&self) -> SnapshotSource {
        self.backend().snapshot_source().unwrap()
    }

    /// Returns once `count` connections of this test wait for a lock.
    pub fn wait_for_blocked(&self, count: i64) {
        let mut client = self.connect();
        let start = Instant::now();
        let sql = "SELECT count(*) FROM pg_stat_activity \
                   WHERE application_name = $1 AND wait_event_type = 'Lock'";
        while client
            .query_one(sql, &[&self.schema])
            .unwrap()
            .get::<_, i64>(0)
            != count
        {
            assert!(start.elapsed().as_secs() < 20, "nothing waits for a lock");
            sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Ok(mut client) = self.config.connect(NoTls) {
            let _ = client.batch_execute(&format!("DROP SCHEMA {} CASCADE", self.schema));
        }
    }
}

/// Skips the test when there is no database.
macro_rules! database {
    ($make:ident, $test:literal) => {
        match Database::$make($test) {
            Some(database) => database,
            None => return,
        }
    };
}
