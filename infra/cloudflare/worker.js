// Shimesu router: maps site hosts to private R2 prefixes, like the CloudFront Function on AWS.
//   report.<base>/        -> report/index.html
//   report.<base>/guide/  -> report/guide/index.html
//   <base>/               -> _shimesu/index.html
// Bindings: BUCKET (R2 bucket), BASE_DOMAIN (plain text).

const SLUG = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

export function prefixFor(host, baseDomain) {
  host = host.toLowerCase();
  baseDomain = baseDomain.toLowerCase();
  if (host === baseDomain) return "_shimesu";
  const suffix = "." + baseDomain;
  if (host.endsWith(suffix)) {
    const slug = host.slice(0, -suffix.length);
    if (SLUG.test(slug)) return slug;
  }
  return null;
}

export function objectKey(prefix, pathname) {
  const key = prefix + decodeURIComponent(pathname);
  return key.endsWith("/") ? key + "index.html" : key;
}

async function notFound(env) {
  const page = await env.BUCKET.get("_shimesu/404.html");
  return new Response(page ? page.body : "Not Found", {
    status: 404,
    headers: { "content-type": "text/html; charset=utf-8", "cache-control": "public, max-age=60" },
  });
}

export default {
  async fetch(request, env) {
    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("Method Not Allowed", { status: 405, headers: { allow: "GET, HEAD" } });
    }
    const url = new URL(request.url);
    const prefix = prefixFor(url.hostname, env.BASE_DOMAIN);
    if (!prefix) return new Response("Not Found", { status: 404 });

    let key;
    try {
      key = objectKey(prefix, url.pathname);
    } catch {
      return new Response("Bad Request", { status: 400 });
    }

    const object = await env.BUCKET.get(key, { onlyIf: request.headers });
    if (object === null) return notFound(env);

    const headers = new Headers();
    object.writeHttpMetadata(headers);
    headers.set("etag", object.httpEtag);
    if (!("body" in object)) return new Response(null, { status: 304, headers });
    return new Response(request.method === "HEAD" ? null : object.body, { headers });
  },
};
