(() => {
  "use strict";

  const api = "https://lain42.top/api/moss/admin/gallery";
  const scope = "lain42-moss-gallery-admin-v1";
  const text = new TextEncoder();

  async function galleryToken(key) {
    const material = await crypto.subtle.importKey("raw", text.encode(key.trim()),
      { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
    const proof = await crypto.subtle.sign("HMAC", material, text.encode(scope));
    return Array.from(new Uint8Array(proof), (byte) => byte.toString(16).padStart(2, "0")).join("");
  }

  function imageData(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result).split(",", 2)[1]);
      reader.onerror = () => reject(new Error("图片读取失败"));
      reader.readAsDataURL(file);
    });
  }

  function button(label, handler) {
    const control = document.createElement("button");
    control.type = "button";
    control.className = "rm-btn-o";
    control.textContent = label;
    control.addEventListener("click", handler);
    return control;
  }

  window.attachMossGalleryAdmin = function (view, onChanged) {
    const refresh = view.querySelector("#rm-refresh-gallery");
    if (!refresh || view.querySelector("#rm-gallery-admin")) return;
    const panel = document.createElement("section");
    panel.id = "rm-gallery-admin";
    panel.className = "rm-card";
    panel.hidden = true;
    panel.innerHTML = `
      <style>
        #rm-gallery-admin { margin:12px 0; }
        #rm-gallery-admin [hidden] { display:none !important; }
        #rm-gallery-admin form, #rm-gallery-admin .rm-admin-list { display:grid; gap:10px; margin:10px 0; }
        #rm-gallery-admin label { display:grid; gap:4px; min-width:0; }
        #rm-gallery-admin :is(input,textarea) { width:100%; box-sizing:border-box; min-height:44px; font-size:16px; }
        #rm-gallery-admin button, #rm-open-gallery-admin { min-height:44px; }
        #rm-gallery-admin article { display:grid; gap:5px; padding:10px; border:1px solid var(--border,#c8d3e0); border-radius:8px; overflow-wrap:anywhere; }
        #rm-gallery-admin .rm-admin-actions { display:flex; flex-wrap:wrap; align-items:center; gap:8px; }
      </style>
      <h3>管理成图画廊</h3>
      <p role="status" aria-live="polite" data-admin-status></p>
      <form data-admin-key>
        <label>Relay 管理密钥<input name="key" type="password" required autocomplete="current-password"></label>
        <button class="rm-btn-o">验证管理密钥</button>
      </form>
      <div data-admin-controls hidden>
        <form data-admin-search>
          <label>查找条目<input name="query" type="search" maxlength="120" placeholder="标题、说明、提示词或 ID"></label>
          <button class="rm-btn-o">查询</button>
        </form>
        <div class="rm-admin-actions" data-admin-tools></div>
        <form data-admin-editor hidden>
          <h4 data-editor-label>上传图片</h4>
          <label>标题<input name="title" maxlength="120"></label>
          <label>说明<textarea name="description" rows="3" maxlength="1000"></textarea></label>
          <label data-gallery-file>图片<input name="image" type="file" accept="image/png,image/jpeg,image/webp"></label>
          <div class="rm-admin-actions">
            <button class="rm-btn-o" data-editor-save>保存</button>
            <button type="button" class="rm-btn-o" data-editor-cancel>取消</button>
          </div>
        </form>
        <div class="rm-admin-list" data-admin-list></div>
        <div class="rm-admin-actions" data-admin-pages></div>
      </div>`;
    const open = button("管理画廊", async () => {
      panel.hidden = !panel.hidden;
      open.setAttribute("aria-expanded", String(!panel.hidden));
      if (panel.hidden || initialized) return;
      initialized = true;
      const saved = localStorage.getItem("lilyco-admin-key");
      if (saved) await authenticate(saved);
    });
    open.id = "rm-open-gallery-admin";
    open.setAttribute("aria-expanded", "false");
    open.setAttribute("aria-controls", panel.id);
    refresh.after(open);
    view.querySelector("#rm-gallery").before(panel);

    const status = panel.querySelector("[data-admin-status]");
    const keyForm = panel.querySelector("[data-admin-key]");
    const controls = panel.querySelector("[data-admin-controls]");
    const search = panel.querySelector("[data-admin-search]");
    const editor = panel.querySelector("[data-admin-editor]");
    const imageLabel = panel.querySelector("[data-gallery-file]");
    const list = panel.querySelector("[data-admin-list]");
    const pages = panel.querySelector("[data-admin-pages]");
    const save = panel.querySelector("[data-editor-save]");
    let initialized = false;
    let token = "";
    let page = 1;
    let editing = null;
    let revision = 0;

    async function request(path = "", method = "GET", body) {
      const headers = { Authorization: `Bearer ${token}` };
      if (body) headers["Content-Type"] = "application/json";
      const response = await fetch(api + path, { method, headers, body: body && JSON.stringify(body) });
      const result = await response.json().catch(() => ({}));
      if (!response.ok || !result.ok) {
        if (response.status === 401) {
          token = "";
          keyForm.hidden = false;
          controls.hidden = true;
        }
        throw new Error(result.error || `请求失败 (${response.status})`);
      }
      return result;
    }

    async function authenticate(key) {
      status.textContent = "正在验证管理密钥…";
      try {
        token = await galleryToken(key);
        await load();
        keyForm.reset();
        keyForm.hidden = true;
        controls.hidden = false;
      } catch (error) {
        status.textContent = error.message;
      }
    }

    function edit(item) {
      editing = item;
      editor.reset();
      editor.hidden = false;
      const title = editor.elements.namedItem("title");
      const image = editor.elements.namedItem("image");
      title.value = item?.title || "";
      title.required = !item;
      editor.elements.namedItem("description").value = item?.description || "";
      image.required = !item;
      imageLabel.hidden = Boolean(item);
      panel.querySelector("[data-editor-label]").textContent = item ? "编辑条目" : "上传图片";
      title.focus();
    }

    async function visibility(item) {
      try {
        await request(`/${encodeURIComponent(item.id)}`, item.hidden ? "PATCH" : "DELETE",
          item.hidden ? { hidden: false } : undefined);
        onChanged();
        await load(item.hidden ? "已恢复到公开画廊" : "已从公开画廊下架");
      } catch (error) {
        status.textContent = error.message;
      }
    }

    async function load(notice = "") {
      const current = ++revision;
      const query = new URLSearchParams({ q: search.elements.namedItem("query").value.trim(), page });
      const data = await request(`?${query}`);
      if (current !== revision) return;
      status.textContent = [notice, `共 ${data.total} 条`].filter(Boolean).join(" · ");
      list.replaceChildren();
      for (const item of data.items) {
        const row = document.createElement("article");
        const title = document.createElement("strong");
        title.textContent = item.title || item.prompt || "未命名";
        const details = document.createElement("span");
        details.textContent = [item.hidden ? "已下架" : "已发布", item.source === "uploaded" ? "管理员上传" : "算力池生成",
          `${item.width}×${item.height}`, item.description].filter(Boolean).join(" · ");
        const actions = document.createElement("div");
        actions.className = "rm-admin-actions";
        actions.append(button("编辑", () => edit(item)), button(item.hidden ? "恢复" : "下架", () => visibility(item)));
        row.append(title, details, actions);
        list.append(row);
      }
      const last = Math.max(1, Math.ceil(data.total / data.page_size));
      const previous = button("上一页", () => { page--; refreshList(); });
      previous.disabled = page <= 1;
      const next = button("下一页", () => { page++; refreshList(); });
      next.disabled = page >= last;
      pages.replaceChildren(previous, document.createTextNode(`${page} / ${last}`), next);
    }

    function refreshList() {
      load().catch((error) => { status.textContent = error.message; });
    }

    keyForm.addEventListener("submit", (event) => {
      event.preventDefault();
      authenticate(keyForm.elements.namedItem("key").value);
    });
    search.addEventListener("submit", (event) => {
      event.preventDefault();
      page = 1;
      refreshList();
    });
    panel.querySelector("[data-admin-tools]").append(button("上传图片", () => edit(null)));
    panel.querySelector("[data-editor-cancel]").onclick = () => { editor.hidden = true; };
    editor.addEventListener("submit", async (event) => {
      event.preventDefault();
      save.disabled = true;
      try {
        const body = {
          title: editor.elements.namedItem("title").value,
          description: editor.elements.namedItem("description").value,
        };
        if (!editing) {
          const file = editor.elements.namedItem("image").files[0];
          if (!file || file.size > 8 * 1024 * 1024) throw new Error("请上传 8 MiB 以内的图片");
          body.image_base64 = await imageData(file);
        }
        await request(editing ? `/${encodeURIComponent(editing.id)}` : "", editing ? "PATCH" : "POST", body);
        if (!editing) {
          page = 1;
          search.reset();
        }
        editor.hidden = true;
        onChanged();
        await load("已保存");
      } catch (error) {
        status.textContent = error.message;
      } finally {
        save.disabled = false;
      }
    });
  };
})();
