# ADR-0040 · Hosted decisions and schedule ownership

Proposed 2026-12-25.

## Context

A second scheduler inside a plugin would duplicate admission, cost
accounting, recovery and replay rules.

## Decision

Run [ABI 2 decisions](0034-app-batches-and-publication.md) through the
existing host. A role describes a template. The host creates agent
instances and owns their sessions, tools and collaboration grants. A
trigger uses the existing signal path only for a watching plan with its
own topic. Keep legacy app manifests readable under their original digest.

## Consequence

Installation cannot start work. A trigger is a request and may still be
rejected at admission. Clock and shared-topic schedules do not advertise
manual runs. Existing schedules can migrate independently of client rollout.
