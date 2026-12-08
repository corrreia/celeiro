export default {
  async fetch(req, env) {
    const o = await env.SHARED.get("interop.txt");
    await env.SHARED.put("from-worker.json", JSON.stringify({ ok: true }), { httpMetadata: { contentType: "application/json" } });
    return Response.json({ text: await o?.text(), type: o?.httpMetadata?.contentType });
  },
};
