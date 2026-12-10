# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.0-rc.12](https://github.com/neo4j-labs/neo4rs/compare/0.9.0-rc.11...0.9.0-rc.12) - 2026-12-10

### Changes

- Bound sending, replies, BEGIN and ROLLBACK, and the wait for the pool ([#326](https://github.com/neo4j-labs/neo4rs/pull/326))
- Do not send a query again when its outcome is unknown ([#323](https://github.com/neo4j-labs/neo4rs/pull/323))
- Discard the connection of a BEGIN that failed or was given up ([#324](https://github.com/neo4j-labs/neo4rs/pull/324))
- Return an error for a login refused with no message ([#325](https://github.com/neo4j-labs/neo4rs/pull/325))
- Retry every failure to connect ([#327](https://github.com/neo4j-labs/neo4rs/pull/327))
- Set TCP_NODELAY on connections ([#322](https://github.com/neo4j-labs/neo4rs/pull/322))
- Bound the whole connection establishment by `connection_timeout` ([#320](https://github.com/neo4j-labs/neo4rs/pull/320))
- Import Duration in doctest
- Merged with #308 changes ([#309](https://github.com/neo4j-labs/neo4rs/pull/309))
- Expose transaction metadata and timeout ([#307](https://github.com/neo4j-labs/neo4rs/pull/307))
- Discard abandoned transactions ([#308](https://github.com/neo4j-labs/neo4rs/pull/308))
