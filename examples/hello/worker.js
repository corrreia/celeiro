export default {
  async fetch(request) {
    const url = new URL(request.url);
    return Response.json({
      hello: "from celeiro",
      url: url.toString(),
      method: request.method,
      ip: request.headers.get("cf-connecting-ip"),
    });
  },
};
