export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    return Response.json({
      hello: env.GREETING,
      url: url.toString(),
      method: request.method,
      ip: request.headers.get("cf-connecting-ip"),
    });
  },
};
