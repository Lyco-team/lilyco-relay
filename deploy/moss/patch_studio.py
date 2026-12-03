"""Update the existing Relay MOSS overlay without rebuilding the gateway SPA."""

import sys
from pathlib import Path


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError("The deployed MOSS overlay has changed: " + old.splitlines()[0])
    return text.replace(old, new, 1)


def studio_js(text):
    text = replace_once(text, '    view.style.display = "block";', '''    view.style.display = "block";
    window.attachMossGalleryAdmin?.(view, () => loadGallery(view));''')
    text = replace_once(text, '      stage.innerHTML = `<div style="color:#b91c1c;font-weight:500">生成失败：${job.error || "未知错误"}</div>`;', '''      const error = document.createElement("div");
      error.setAttribute("role", "alert");
      error.style.color = "#b91c1c";
      error.textContent = job.error === "broker restarted"
        ? "这次生成在队列重启期间中断，请重新提交。"
        : `生成失败：${job.error || "未知错误"}`;
      stage.replaceChildren(error);''')
    start = '        card.innerHTML = `<img src="${fullUrl}" loading="lazy">'
    old = next((line for line in text.splitlines() if line.startswith(start)), None)
    if old is None:
        raise ValueError("The deployed gallery card has changed")
    return replace_once(text, old, '''        const image = document.createElement("img");
        image.src = fullUrl;
        image.loading = "lazy";
        image.alt = it.title || "画廊成图";
        const caption = document.createElement("div");
        caption.className = "rm-gcap";
        const title = document.createElement("b");
        title.textContent = it.title || it.prompt;
        caption.append(title);
        if (it.description) {
          const description = document.createElement("div");
          description.textContent = it.description;
          caption.append(description);
        }
        const info = document.createElement("div");
        info.style.fontSize = "11px";
        info.textContent = it.source === "uploaded" ? `${it.width}×${it.height} · 管理员上传`
          : `${it.width}×${it.height} · ${it.elapsed_s || "-"}s · ${it.worker_gpu || "GPU"}`;
        caption.append(info);
        card.append(image, caption);''')


def studio_html(text):
    return replace_once(text, '<script defer src="/relay/assets/relay-moss-studio-20261125.js?v=3"></script>',
                        '<script defer src="/relay/assets/moss-gallery-admin-v1.js"></script>\n'
                        '    <script defer src="/relay/assets/relay-moss-studio-gallery-v1.js"></script>')


if __name__ == "__main__":
    original_js, original_html, output = map(Path, sys.argv[1:])
    (output / "relay-moss-studio-gallery-v1.js").write_text(studio_js(original_js.read_text()), encoding="utf-8")
    (output / "index.html").write_text(studio_html(original_html.read_text()), encoding="utf-8")
