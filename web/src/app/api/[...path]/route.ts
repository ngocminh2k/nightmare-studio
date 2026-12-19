import { NextRequest, NextResponse } from "next/server";

const backendBaseUrl = process.env.NIGHTMARE_API_BASE_URL ?? "http://127.0.0.1:8000";

// Streaming responses (SSE at /api/events) must never be cached or statically evaluated.
export const dynamic = "force-dynamic";
export const runtime = "nodejs";

async function proxy(request: NextRequest, context: { params: Promise<{ path: string[] }> }) {
  const { path } = await context.params;
  const upstream = new URL(`/api/${path.join("/")}`, backendBaseUrl);
  upstream.search = request.nextUrl.search;

  const headers: Record<string, string> = {};
  const contentType = request.headers.get("content-type");
  if (contentType) headers["content-type"] = contentType;
  const accept = request.headers.get("accept");
  if (accept) headers.accept = accept;
  // The browser sends this on an EventSource reconnect; without forwarding it the
  // stream would replay from the newest row instead of resuming.
  const lastEventId = request.headers.get("last-event-id");
  if (lastEventId) headers["last-event-id"] = lastEventId;

  try {
    const response = await fetch(upstream, {
      method: request.method,
      headers,
      body: ["GET", "HEAD"].includes(request.method) ? undefined : await request.arrayBuffer(),
      cache: "no-store",
    });
    const upstreamType = response.headers.get("content-type") ?? "application/json";
    const streamed = upstreamType.startsWith("text/event-stream");
    return new NextResponse(response.body, {
      status: response.status,
      headers: {
        "content-type": upstreamType,
        "cache-control": streamed ? "no-cache, no-transform" : "no-store",
        ...(streamed ? { "x-accel-buffering": "no", connection: "keep-alive" } : {}),
      },
    });
  } catch {
    return NextResponse.json({ detail: `Nightmare Studio API is unavailable at ${backendBaseUrl}` }, { status: 503 });
  }
}

export const GET = proxy;
export const POST = proxy;
export const PATCH = proxy;
export const DELETE = proxy;
