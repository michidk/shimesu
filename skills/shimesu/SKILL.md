---
name: shimesu
description: >
  Publish static files (an HTML file, a build directory, or a zip) to a stable HTTPS URL
  with the shimesu CLI, on the user's own AWS or Cloudflare installation, and list,
  inspect, or delete published sites. Use when the user wants to share, host, publish,
  or deploy a report, page, presentation, docs build, or other static output as a link,
  or mentions shimesu. Not for dynamic apps, servers, or build steps.
metadata:
  version: 2
---

# shimesu

`shimesu` turns a local file or directory into `https://<slug>.<base-domain>`. Always use the
CLI; never call S3, R2, CloudFront, or DynamoDB directly, because that skips slug validation,
site records, pruning, and cache invalidation.

## Publish (the common case)

```bash
shimesu publish ./report.html --yes --json
shimesu publish ./dist --site docs --yes --json
```

- Always pass `--yes --json` when running non-interactively. Without `--yes`, replacing an
  existing site needs a prompt, and in JSON or non-TTY mode that is an error.
- Each publish is a full snapshot: files missing from the new input are deleted from the site.
  Publishing to an existing slug replaces that site. Check `shimesu site list --json` first if
  you are not sure the slug is free.
- The slug comes from `--site`, or from the file stem or directory name (`report.html` →
  `report`, `./dist` → `dist`). It is lowercased, then must be 1–63 letters, digits, or inner
  hyphens; `www`, `api`, `admin`, `mail` and a few other names are reserved. Prefer an explicit
  `--site`; `dist` and `build` make poor URLs.
- A single file is served as the site's `index.html`. Directories and zips keep their tree.
- Limits: 500 MB and 10,000 files per publish. The path itself must not be a symlink.
- The command does not build anything. Run the project's build first and publish its output.

Result (stdout):

```json
{
  "schema_version": "1",
  "slug": "docs",
  "url": "https://docs.pages.example.com",
  "deployment_id": "01J...",
  "file_count": 12,
  "total_bytes": 204800,
  "uploaded": 5,
  "skipped": 7,
  "deleted": 1,
  "updated_at": "2026-07-23T10:00:00Z",
  "invalidation_id": "ABCDE12345"
}
```

Give the user `url`. On AWS the CDN invalidation takes about a minute, and a brand-new
subdomain can take a few minutes for DNS. On Cloudflare `invalidation_id` is `null` and
content is live immediately.

## Sites

```bash
shimesu site list --json             # all sites with url, deployment_id, updated_at
shimesu site inspect docs --json     # one site
shimesu site delete docs --yes --json             # removes files under docs/ and the record
shimesu site delete docs --keep-files --yes --json  # removes only the record
```

Delete only sites the user asked you to delete. Deletion is limited to that site's prefix.

## Errors

In JSON mode a failure writes this to stderr and exits nonzero:

```json
{ "schema_version": "1", "error": true, "error_category": "not_found", "message": "...", "exit_code": 6 }
```

| Exit | Category | Typical cause | What to do |
|---|---|---|---|
| 2 | `usage` | Missing flag, or a prompt was needed in non-interactive mode | Add `--yes`, or fix the arguments |
| 3 | `config` | Bad config file, missing `CLOUDFLARE_API_TOKEN` or account ID | Tell the user what is missing |
| 4 | `aws_auth` / `cloudflare_auth` | Expired or under-scoped credentials | Ask the user to refresh credentials |
| 5 | `aws_throttled` | Rate limited | Wait and retry once |
| 6 | `not_found` | No installation, or unknown slug | Run `shimesu doctor --json`; check `--stack` |
| 7 | `validation` | Bad slug, path, or size | Fix the input |
| 8 | `timeout` | Slow cloud operation | Retry; run `shimesu status --json` |

When anything is unclear, run `shimesu doctor --json` first. It checks credentials and every
installation resource and says which one failed.

## Configuration

Usually already set up by the operator. `~/.config/shimesu/config.toml`:

```toml
[installation]
stack_name = "shimesu"        # or --stack / SHIMESU_STACK
region     = "eu-central-1"   # AWS only; or --region / AWS_REGION
# profile  = "my-profile"     # AWS only; or --profile / AWS_PROFILE
# provider = "cloudflare"     # default "aws"; or --provider / SHIMESU_PROVIDER
# account_id = "<32 hex>"     # Cloudflare only; or CLOUDFLARE_ACCOUNT_ID
```

AWS uses the standard credential chain. Cloudflare reads the token from
`CLOUDFLARE_API_TOKEN` only. Never write credentials into files.

## Installation management: operator approval required

These commands create or remove cloud infrastructure, cost money, or destroy data. Run them only
when the user explicitly asks for that specific action, and show them the command first.

| Command | Effect |
|---|---|
| `shimesu status --json` | Read-only: installation outputs and health. Safe to run. |
| `shimesu stack init --domain pages.example.com` | Provisions an installation. AWS: certificate and data-plane stacks; `--hosted-zone-id` adds Route 53 records. Cloudflare: R2 bucket, Worker, routes, DNS (zone must be on Cloudflare). Rerunning resumes. |
| `shimesu stack update` | Applies the current template and landing page after a CLI upgrade. |
| `shimesu stack destroy --confirm` | Removes serving infrastructure; keeps content and site records. |
| `shimesu stack teardown --confirm-data-loss` | Permanently deletes all content, records, and the managed certificate. Irreversible. |

`--yes` never replaces `--confirm` or `--confirm-data-loss`. On Cloudflare, a `tls_warning`
from `stack init` means the base domain is below the zone apex and site subdomains have no
certificate; tell the user, who can order an advanced certificate or use the apex.

## Recovering files without the CLI

Read-only, for when the CLI is unavailable. Do not publish this way.

```bash
# AWS: find the bucket, then copy a site out
aws cloudformation describe-stacks --stack-name shimesu --query 'Stacks[0].Outputs'
aws s3 sync s3://<BucketName>/docs/ ./recovered-docs/
```

On Cloudflare the bucket is `<stack>-content`; each site lives under `<slug>/` and site records
under `_meta/sites/`.
