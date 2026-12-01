# Changelog

All notable changes to this project are documented in this file.

This project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Write changes under `## [Unreleased]`, grouped by `### Breaking`, `### Added`, `### Changed`, `### Fixed` and similar headings.
The release workflow derives the version from them: `Breaking` or `Removed` bumps major (minor before 1.0),
`Added`, `Changed` or `Deprecated` bumps minor, anything else bumps patch.

## [Unreleased]

## [0.3.0] - 2026-12-01

### Added

- `Encode::size_hint`, with implementations for strings, byte slices, arrays, `Cow`, `Vec` and derived types; `to_vec` reserves the hinted capacity.
- `to_vec_with_capacity` for callers that know the encoded size.

### Changed

- Frame-header widening is no longer marked cold, and `to_vec` of values with a size hint no longer grows its buffer.

## [0.2.0] - 2026-11-16

### Breaking

- `Error` gains the `InvalidJsonTag` and `JsonTooDeep` variants, so an exhaustive `match` on it no longer compiles.

### Added

- `Json`, a type for JSON values: tagged binary on the wire, the value itself in the JSON form and in `tyxrs`.
- `Reader.zigzagSafe` and `Reader.varintSafe` in `tyxrs`, reading a varint as a `number` when it is a safe integer and as a `bigint` otherwise.

## [0.1.0] - 2026-11-05

### Added

- `tyxrs`, a TypeScript runtime package that generates types from an IR schema and encodes and decodes values in Node and browsers.

## [0.0.0] - 2026-10-23

### Added

- Initial release.
