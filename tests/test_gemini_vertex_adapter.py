"""Unit tests for Google Cloud Vertex AI `:generateContent` support in GeminiAdapter."""

from __future__ import annotations

import base64
import io
import json
from unittest.mock import patch

from PIL import Image

from app.platform.adapters.gemini import GeminiAdapter


def _make_chroma_png_bytes() -> bytes:
    """Create a 64x64 RGB PNG with pure #00FF00 backdrop, crimson frame, and enclosed green hole."""
    img = Image.new("RGB", (64, 64), (0, 255, 0))
    for y in range(12, 52):
        for x in range(12, 52):
            img.putpixel((x, y), (140, 20, 30))
    # Enclosed green pocket inside subject (e.g. between arm and torso)
    for y in range(26, 38):
        for x in range(26, 38):
            img.putpixel((x, y), (0, 255, 0))
    buf = io.BytesIO()
    img.save(buf, format="PNG")
    return buf.getvalue()


def test_vertex_generate_image_transparent_converts_chroma_to_rgba():
    adapter = GeminiAdapter(
        "gemini",
        base_url="https://aiplatform.googleapis.com",
        image_path="/v1beta1/projects/test-proj/locations/global/publishers/google/models/{model}:generateContent",
        image_model="gemini-nano-banana-3",
    )
    raw_png = _make_chroma_png_bytes()
    response_body = json.dumps(
        {
            "candidates": [
                {
                    "content": {
                        "parts": [
                            {
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": base64.b64encode(raw_png).decode("ascii"),
                                }
                            }
                        ]
                    }
                }
            ]
        }
    ).encode("utf-8")

    with patch("app.platform.adapters.gemini.http_post_json", return_value=response_body) as mock_post:
        out_bytes, doc, model = adapter.generate_image(
            "A noir detective standing",
            aspect_ratio="1:1",
            image_size="2K",
            background="transparent",
        )

    assert model == "gemini-nano-banana-3"
    assert "candidates" in doc
    called_url, called_payload = mock_post.call_args[0][0], mock_post.call_args[0][1]
    assert called_url.endswith("/models/gemini-nano-banana-3:generateContent")
    assert called_payload["generationConfig"]["responseModalities"] == ["IMAGE"]
    assert called_payload["generationConfig"]["imageConfig"]["aspectRatio"] == "1:1"
    assert called_payload["generationConfig"]["imageConfig"]["imageSize"] == "2K"

    out_img = Image.open(io.BytesIO(out_bytes))
    assert out_img.mode == "RGBA"
    # Outer backdrop pixel is fully transparent with zeroed RGB (no hidden green!)
    assert out_img.getpixel((2, 2)) == (0, 0, 0, 0)
    # Enclosed green hole inside subject is ALSO removed cleanly
    assert out_img.getpixel((32, 32)) == (0, 0, 0, 0)
    # Subject ring pixel remains fully opaque
    assert out_img.getpixel((18, 18))[3] == 255


def test_vertex_generate_image_opaque_preserves_rgb_bytes():
    adapter = GeminiAdapter(
        "gemini",
        base_url="https://aiplatform.googleapis.com",
        image_path="/v1beta1/projects/test-proj/locations/global/publishers/google/models/{model}:generateContent",
        image_model="gemini-nano-banana-3",
    )
    raw_png = _make_chroma_png_bytes()
    response_body = json.dumps(
        {
            "candidates": [
                {
                    "content": {
                        "parts": [
                            {
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": base64.b64encode(raw_png).decode("ascii"),
                                }
                            }
                        ]
                    }
                }
            ]
        }
    ).encode("utf-8")

    with patch("app.platform.adapters.gemini.http_post_json", return_value=response_body):
        out_bytes, _, _ = adapter.generate_image(
            "Dark rainy hallway",
            aspect_ratio="16:9",
            image_size="2K",
            background="opaque",
        )

    assert out_bytes == raw_png


def test_vertex_generate_image_retries_on_429_resource_exhausted():
    from app.platform.contracts import ProviderQuotaExceeded

    adapter = GeminiAdapter(
        "gemini",
        base_url="https://aiplatform.googleapis.com",
        image_path="/v1beta1/projects/test-proj/locations/global/publishers/google/models/{model}:generateContent",
        image_model="gemini-nano-banana-3",
    )
    raw_png = _make_chroma_png_bytes()
    ok_body = json.dumps(
        {
            "candidates": [
                {
                    "content": {
                        "parts": [
                            {
                                "inlineData": {
                                    "mimeType": "image/png",
                                    "data": base64.b64encode(raw_png).decode("ascii"),
                                }
                            }
                        ]
                    }
                }
            ]
        }
    ).encode("utf-8")

    err_429 = ProviderQuotaExceeded("HTTP 429 RESOURCE_EXHAUSTED", provider_id="gemini")
    with (
        patch("app.platform.adapters.gemini.http_post_json", side_effect=[err_429, ok_body]) as mock_post,
        patch("app.platform.adapters.gemini.time.sleep") as mock_sleep,
    ):
        out_bytes, _, _ = adapter.generate_image(
            "Dark hallway",
            aspect_ratio="16:9",
            image_size="2K",
            background="opaque",
        )

    assert out_bytes == raw_png
    assert mock_post.call_count == 2
    mock_sleep.assert_called()
