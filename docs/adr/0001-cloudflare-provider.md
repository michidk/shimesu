# ADR 0001: Cloudflare as a second provider

- Status: accepted
- Date: 2026-12-23

## Context

`AGENTS.md` made AWS the only target and listed multi-cloud support as a non-goal. The operator
asked for the same CLI to also run on Cloudflare, behind provider traits rather than a fork.

## Decision

Commands are written against two traits in `src/commands`:

- `ControlPlane` (`control_plane.rs`): `init`, `update`, `destroy`, `teardown`, `status`,
  `doctor`. The AWS implementation delegates to the existing CloudFormation code unchanged.
- `DataPlane` (`data_plane.rs`): a `ContentStore` (site files), a `SiteStore` (site records),
  the base domain, and `invalidate`. `publish` and `site list|inspect|delete` are generic over it.

The provider is chosen with `--provider`, `SHIMESU_PROVIDER`, or `provider` under
`[installation]`, defaulting to `aws`. Dispatch is a plain `match`; the traits use `async fn`
and are not object safe, and there are only two providers.

The Cloudflare provider uses:

| Concern | AWS | Cloudflare |
| --- | --- | --- |
| Files | S3 bucket | R2 bucket `<stack>-content`, through the same `S3ContentStore` |
| Site records | DynamoDB | `_meta/sites/<slug>.json` objects in the R2 bucket |
| Routing | CloudFront Function + OAC | Worker `<stack>-router` with an R2 binding (`infra/cloudflare/worker.js`) |
| TLS | ACM certificate stack | Cloudflare edge certificates |
| DNS | Route 53 or external CNAMEs | Proxied `AAAA 100::` records for the base domain and wildcard |
| Provisioning | CloudFormation | Idempotent REST calls from the CLI |
| Ownership proof | Resource tags | `_meta/installation.json` in the bucket and a `shimesu:<stack>` DNS comment |
| Cache refresh | CloudFront invalidation | None: the Worker reads R2 directly |

Site records live in the bucket because a second store (D1) would add a resource and a second
API for a lookup-and-list access pattern that object storage handles (see the metadata section
of `AGENTS.md`). The AWS provider keeps DynamoDB, so existing installations need no migration.

## Consequences

- Credentials: a Cloudflare API token from `CLOUDFLARE_API_TOKEN` plus an account ID. R2's
  S3-API keys are derived from that token (key ID = token ID, secret = SHA-256 of the token), so
  the CLI constructs those credentials itself, unlike on AWS.
- Cost: R2 has no egress fees and a free tier; Workers are free up to 100k requests/day, then
  need the $5/month paid plan. A base domain below the zone apex (for example
  `static.example.com`) needs an advanced edge certificate for `*.static.example.com`;
  Universal SSL covers only the apex and one wildcard level. `stack init` reports this as
  `tls_warning`.
- R2 has no object versioning, so the "recover from S3 versions" path does not exist on
  Cloudflare. `stack destroy` still retains the bucket; only `stack teardown` deletes it.
- Site record writes are read-modify-write, not atomic like DynamoDB's update. Acceptable for
  the single-operator MVP.
- JSON contracts: AWS output is unchanged except `publish.invalidation_id`, which is `null` on
  Cloudflare. Cloudflare `stack` and `status` commands have their own output shapes with a
  `provider: "cloudflare"` field. Doctor gains `installation` and `worker` check names.
- The Cloudflare path has unit tests with fakes and a Worker self-check, but no test against a
  real account yet.
