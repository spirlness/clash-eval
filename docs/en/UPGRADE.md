# Upgrade and rollback

[中文](../UPGRADE.md) · [Home](../../README.en.md)

1. Record the old binary version, hash, working directory and arguments. Disable scheduling, wait for maintenance to finish and stop daemon and serve. Check status and outstanding transactions. Recover with the old version first if needed. Never run both installations together.
2. Privately back up the old tree, external settings, tokens, active subscriptions, transaction state and client profile. [Verify and extract](QUICKSTART.md) into a separate directory and stop before init. Copy required settings and data. Check CNODES_ROOT, CNODES_CONFIG and absolute paths. Keep test outputs away from production.
3. For v1.3 preview the migration below before applying. Compare settings.yaml.v1.bak with the original hash. The redacted preview cannot serve as configuration. From v2.0.1 with the same schema, only validate and plan. Stop on unknown versions or backup conflicts. Keep both originals and avoid init --force.
4. Verify budget, targets and token continuity before switching the launcher, restoring services and scheduling, then check status --check.

Run in the installation directory. On Windows replace ./cnodes with .\cnodes.cmd. The first two lines are for v1 only.

```sh
./cnodes config migrate --config config/settings.yaml
./cnodes config migrate --apply --config config/settings.yaml
./cnodes config validate --config config/settings.yaml
./cnodes maintain --plan --json --publish none
```

**Rollback** on failed validation, unexpected plans or service failure. Stop the new scheduler and processes. Resolve pending transactions with the version that created them. A binary downgrade does not undo a PC publication. Restore that separately using the matching backup. Switch back to the old folder, arguments and matching configuration (a verified .v1.bak for v1). Check hashes, original token and service before re-enabling scheduling.
