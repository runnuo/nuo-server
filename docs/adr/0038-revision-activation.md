# ADR-0038 · Immutable revisions and explicit activation

Proposed 2026-12-25.

## Context

Templates can request more authority than an operator intends. Overwriting
a named plugin in place would also change running plans without review.

## Decision

Pack only declared assets and bind their bytes into a content digest.
Publish the checked revision atomically. Keep role installation, spawn
grants, plan activation and remote access under separate owner control.
A draft substitutes the selected digest, plan ID and session into one
paused schedule. It never merges a package's top-level configuration.

## Consequence

An operator can stage two versions, inspect their differences and pin a
plan explicitly. Keep the old revision and its ledger through migration.
Removing a revision makes its actions unavailable. Existing grants and
ledgers require separate management.
