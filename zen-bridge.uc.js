/*
 * zen-bridge.uc.js — privileged browser side of the Zen MCP integration.
 *
 * Loaded by fx-autoconfig into every Zen browser window. It polls the local
 * HTTP broker, executes commands against gBrowser / gZenWorkspaces with full
 * chrome privileges, and posts results back. No extension, no WebExtension
 * permissions, no CDP/WebDriver required.
 */

const BROKER = "http://127.0.0.1:8765";
const TOKEN = "zen-mcp-local";
const CLIENT = "zen-bridge-" + Math.random().toString(36).slice(2);
const POLL_MS = 750;
const ID_ATTR = "data-zen-mcp-id";

let started = false;
let tabSeq = 0;

function log(...args) {
  console.log("[zen-mcp]", ...args);
}
function warn(...args) {
  console.warn("[zen-mcp]", ...args);
}

log("script evaluated", typeof window.gBrowser !== "undefined", typeof window.gZenWorkspaces !== "undefined");

// Durable diagnostics: write to /tmp so we can confirm loading without the console.
const MARKER_PATH = "/tmp/zen-mcp-bridge.log";
function mark(msg) {
  const text = new Date().toISOString() + " " + msg + "\n";
  try {
    if (typeof IOUtils !== "undefined" && IOUtils.writeFile) {
      IOUtils.writeFile(MARKER_PATH, new TextEncoder().encode(text), {
        append: true,
      });
      return;
    }
  } catch (e) {
    /* fall through */
  }
  try {
    const file = Components.classes["@mozilla.org/file/local;1"].createInstance(Ci.nsIFile);
    file.initWithPath(MARKER_PATH);
    const stream = Components.classes[
      "@mozilla.org/network/file-output-stream;1"
    ].createInstance(Ci.nsIFileOutputStream);
    stream.init(file, 0x02 | 0x08 | 0x10, 0o600, 0); // write | create | append
    stream.write(text, text.length);
    stream.close();
  } catch (e) {
    /* nothing else we can do */
  }
}

mark("script evaluated; window=" + (typeof window.gBrowser !== "undefined") + ", spaces=" + (typeof window.gZenWorkspaces !== "undefined"));
window.addEventListener("error", event => {
  mark(
    "ERROR " +
      event.message +
      " @ " +
      (event.filename || "?") +
      ":" +
      event.lineno +
      ":" +
      event.colno
  );
});

// ---------------------------------------------------------------- HTTP layer

function netUtilRequest(path, options = {}) {
  return new Promise((resolve, reject) => {
    try {
      const method = options.method || "GET";
      const uri = Services.io.newURI(BROKER + path);
      const flags =
        Ci.nsIChannel.LOAD_BYPASS_CACHE |
        Ci.nsIChannel.LOAD_ANONYMOUS |
        Ci.nsIChannel.LOAD_DOCUMENT_URI;
      const channel = Services.io.newChannelFromURI2(
        uri,
        null,
        Services.scriptSecurityManager.getSystemPrincipal(),
        null,
        flags
      );
      const http = channel.QueryInterface(Ci.nsIHttpChannel);
      http.setRequestHeader("X-Zen-Mcp-Token", TOKEN, false);
      http.setRequestHeader("Cache-Control", "no-cache", false);
      if (method === "POST") {
        http.requestMethod = "POST";
        http.setRequestHeader("Content-Type", "application/json", false);
        const body = options.body || "";
        const stream = Components.classes[
          "@mozilla.org/io/string-input-stream;1"
        ].createInstance(Components.interfaces.nsIStringInputStream);
        stream.setData(body, -1);
        channel
          .QueryInterface(Components.interfaces.nsIUploadChannel2)
          .setUploadStream(stream, "application/json", body.length, false);
      }
      const NetUtil = Components.classes[
        "@mozilla.org/network/util;1"
      ].getService(Components.interfaces.nsINetUtil);
      NetUtil.asyncFetch(channel, (input, status) => {
        if (!Components.isSuccessCode(status)) {
          reject(new Error(`netutil ${path}: status ${status}`));
          return;
        }
        try {
          const text = NetUtil.readInputStreamToString(
            input,
            input.available()
          );
          resolve(text ? JSON.parse(text) : {});
        } catch (e) {
          reject(e);
        }
      });
    } catch (e) {
      reject(e);
    }
  });
}

async function fetchRequest(path, options = {}) {
  const headers = { "X-Zen-Mcp-Token": TOKEN, "Cache-Control": "no-cache" };
  if (options.body) headers["Content-Type"] = "application/json";
  const response = await fetch(BROKER + path, {
    method: options.method || "GET",
    headers,
    body: options.body || undefined,
    cache: "no-store",
    credentials: "omit",
  });
  if (!response.ok) throw new Error(`broker ${path}: HTTP ${response.status}`);
  const text = await response.text();
  return text ? JSON.parse(text) : {};
}

function xhrRequest(path, options = {}) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest({ mozSystem: true });
    xhr.open(options.method || "GET", BROKER + path, true);
    xhr.setRequestHeader("X-Zen-Mcp-Token", TOKEN);
    if (options.body) xhr.setRequestHeader("Content-Type", "application/json");
    xhr.onload = () => {
      if (xhr.status < 200 || xhr.status >= 300) {
        reject(new Error(`broker ${path}: HTTP ${xhr.status}`));
        return;
      }
      try {
        resolve(xhr.responseText ? JSON.parse(xhr.responseText) : {});
      } catch (e) {
        reject(e);
      }
    };
    xhr.onerror = () => reject(new Error(`broker ${path}: XHR failed`));
    xhr.send(options.body || null);
  });
}

async function request(path, options = {}) {
  try {
    return await netUtilRequest(path, options);
  } catch (e) {
    // fall through
  }
  try {
    return await fetchRequest(path, options);
  } catch (e) {
    return xhrRequest(path, options);
  }
}

// ------------------------------------------------------------ browser access

function browser() {
  return window.gBrowser || window._gBrowser || null;
}
function spaces() {
  return window.gZenWorkspaces || window.gZenSpaces || null;
}

function allTabs() {
  const sm = spaces();
  if (sm && sm.allStoredTabs) {
    // Zen caches this list; invalidate it so newly moved/closed tabs show up.
    if (sm._allStoredTabs) delete sm._allStoredTabs;
    try {
      return Array.from(sm.allStoredTabs || []);
    } catch (e) {
      warn("allStoredTabs failed", e);
    }
  }
  const gb = browser();
  return gb ? Array.from(gb.tabs || []) : [];
}

function tabId(tab) {
  let id = tab.getAttribute && tab.getAttribute(ID_ATTR);
  if (!id) {
    id = `t${++tabSeq}_${Date.now().toString(36)}`;
    if (tab.setAttribute) tab.setAttribute(ID_ATTR, id);
  }
  return id;
}

function findTab(id) {
  return allTabs().find(t => tabId(t) === id) || null;
}

function allWorkspaces() {
  const sm = spaces();
  if (!sm || typeof sm.getWorkspaces !== "function") return [];
  try {
    return Array.from(sm.getWorkspaces() || []);
  } catch (e) {
    warn("getWorkspaces failed", e);
    return [];
  }
}

function resolveWorkspace(value) {
  const sm = spaces();
  const list = allWorkspaces();
  if (!value) {
    const active = sm && sm.activeWorkspace;
    return list.find(w => w.uuid === active) || null;
  }
  const needle = String(value).toLowerCase();
  return (
    list.find(w => w.uuid === value || w.name === value) ||
    list.find(w => String(w.name || "").toLowerCase() === needle) ||
    null
  );
}

function tabInfo(tab) {
  const gb = browser();
  let url = "";
  let title = "";
  try {
    const browserEl = tab.linkedBrowser || (gb && gb.getBrowserForTab && gb.getBrowserForTab(tab));
    url = (browserEl && browserEl.currentURI && browserEl.currentURI.spec) || tab.getAttribute("url") || "";
    title = tab.getAttribute("label") || (browserEl && browserEl.contentTitle) || "";
  } catch (e) {
    /* keep whatever we got */
  }
  const workspaceId = tab.getAttribute("zen-workspace-id") || "";
  const sm = spaces();
  let workspaceName = workspaceId;
  try {
    if (sm && sm.getWorkspaceFromId) {
      workspaceName = sm.getWorkspaceFromId(workspaceId)?.name || workspaceId;
    }
  } catch (e) {
    /* ignore */
  }
  return {
    id: tabId(tab),
    url,
    title,
    workspaceId,
    workspaceName,
    containerId: parseInt(tab.getAttribute("usercontextid") || "0", 10) || 0,
    pinned: !!(tab.pinned || tab.hasAttribute("pinned")),
    essential: tab.hasAttribute("zen-essential"),
    hidden: !!(tab.collapsed || tab.hasAttribute("zen-glance-tab") || !tab.visible),
    visible: !!tab.visible,
    selected: !!tab.selected,
    discarded: tab.hasAttribute("discarded"),
  };
}

// ---------------------------------------------------------------- utilities

function normalizeUrl(url, opts) {
  try {
    const u = new URL(url);
    u.protocol = u.protocol.toLowerCase();
    u.hostname = u.hostname.toLowerCase();
    if (opts.ignore_fragment !== false) u.hash = "";
    if (opts.strip_tracking !== false) {
      const tracking = /^(utm_|fbclid$|gclid$|gbraid$|wbraid$|mc_cid$|mc_eid$|igshid$|ref$|source$|spm$)/i;
      for (const key of Array.from(u.searchParams.keys())) {
        if (tracking.test(key)) u.searchParams.delete(key);
      }
    }
    if (opts.ignore_query === true) u.search = "";
    return u.toString();
  } catch (e) {
    return String(url || "").trim();
  }
}

function prototypeMethods(obj) {
  const names = new Set();
  let current = obj;
  while (current && current !== Object.prototype) {
    for (const name of Object.getOwnPropertyNames(current)) {
      if (name !== "constructor") names.add(name);
    }
    current = Object.getPrototypeOf(current);
  }
  return Array.from(names).sort();
}

// ------------------------------------------------------------------ commands

async function execute(command, params = {}) {
  const sm = spaces();
  const gb = browser();

  switch (command) {
    case "introspect": {
      const sample = allTabs()[0];
      const zenGlobals = Object.getOwnPropertyNames(window)
        .filter(k => /zen|workspace|space/i.test(k))
        .sort();
      return {
        browser: {
          userAgent: navigator.userAgent,
          gBrowser: !!gb,
          gZenWorkspaces: !!sm,
          activeWorkspace: sm && sm.activeWorkspace,
          loaderInfo: (() => {
            try {
              return typeof UC_API !== "undefined" && UC_API.Runtime
                ? (UC_API.Runtime.loaderInfo ?? null)
                : null;
            } catch (e) {
              return String(e);
            }
          })(),
        },
        workspaces: allWorkspaces().map(w => ({
          id: w.uuid,
          name: w.name,
          icon: w.icon,
          containerId: w.containerTabId,
        })),
        workspaceManagerMethods: sm ? prototypeMethods(sm) : [],
        zenGlobals,
        tabCount: allTabs().length,
        tabSampleAttributes: sample
          ? Array.from(sample.attributes || []).map(a => a.name).sort()
          : [],
        bridgeClient: CLIENT,
      };
    }

    case "get_active_workspace": {
      if (!sm) throw new Error("gZenWorkspaces is not available");
      const w = sm.getActiveWorkspaceFromCache
        ? sm.getActiveWorkspaceFromCache()
        : resolveWorkspace(sm.activeWorkspace);
      return { id: sm.activeWorkspace, name: w && w.name ? w.name : null };
    }

    case "list_workspaces": {
      return allWorkspaces().map(w => ({
        id: w.uuid,
        name: w.name,
        icon: w.icon || null,
        containerId: typeof w.containerTabId === "number" ? w.containerTabId : 0,
        active: sm ? w.uuid === sm.activeWorkspace : false,
        tabCount: allTabs().filter(t => t.getAttribute("zen-workspace-id") === w.uuid).length,
      }));
    }

    case "list_tabs": {
      let tabs = allTabs();
      if (params.workspace) {
        const w = resolveWorkspace(params.workspace);
        if (!w) throw new Error(`workspace not found: ${params.workspace}`);
        tabs = tabs.filter(t => t.getAttribute("zen-workspace-id") === w.uuid);
      }
      if (params.includeEssentials !== true) {
        tabs = tabs.filter(t => !t.hasAttribute("zen-essential"));
      }
      if (params.includeHidden === false) {
        tabs = tabs.filter(t => t.visible);
      }
      return tabs.map(tabInfo);
    }

    case "get_workspace_tabs": {
      if (!params.workspace) throw new Error("workspace is required");
      const w = resolveWorkspace(params.workspace);
      if (!w) throw new Error(`workspace not found: ${params.workspace}`);
      return allTabs()
        .filter(t => t.getAttribute("zen-workspace-id") === w.uuid)
        .filter(t => !t.hasAttribute("zen-essential"))
        .map(tabInfo);
    }

    case "close_duplicate_tabs": {
      if (!gb) throw new Error("gBrowser is not available");
      const opts = params || {};
      let tabs = allTabs().filter(t => !t.hasAttribute("zen-essential"));
      if (opts.workspace) {
        const w = resolveWorkspace(opts.workspace);
        if (!w) throw new Error(`workspace not found: ${opts.workspace}`);
        tabs = tabs.filter(t => t.getAttribute("zen-workspace-id") === w.uuid);
      }
      const groups = new Map();
      for (const tab of tabs) {
        const info = tabInfo(tab);
        if (!info.url || info.url.startsWith("about:")) continue;
        const key =
          (opts.container_sensitive === false ? "" : `${info.containerId}|`) +
          normalizeUrl(info.url, opts);
        if (!groups.has(key)) groups.set(key, []);
        groups.get(key).push({ tab, info });
      }
      const duplicates = Array.from(groups.entries())
        .filter(([, entries]) => entries.length > 1)
        .map(([key, entries]) => ({
          key,
          urls: entries.map(e => e.info.url),
          keep: entries[0].info.id,
          close: entries.slice(1).map(e => e.info.id),
        }));
      const dryRun = opts.dry_run !== false;
      const closed = [];
      const skipped = [];
      if (!dryRun) {
        for (const group of duplicates) {
          for (const id of group.close) {
            const tab = findTab(id);
            if (!tab) continue;
            if (tab.selected || tab.pinned) {
              skipped.push(id);
              continue;
            }
            gb.removeTab(tab);
            closed.push(id);
          }
        }
      }
      return {
        dryRun,
        duplicateGroups: duplicates.length,
        duplicates: duplicates,
        closed,
        skipped,
      };
    }

    case "move_tabs": {
      if (!sm) throw new Error("gZenWorkspaces is not available");
      if (!Array.isArray(params.tab_ids) || !params.tab_ids.length) {
        throw new Error("tab_ids must be a non-empty array");
      }
      const w = resolveWorkspace(params.workspace);
      if (!w) throw new Error(`workspace not found: ${params.workspace}`);
      const tabs = params.tab_ids.map(findTab).filter(Boolean);
      const missing = params.tab_ids.filter(id => !findTab(id));
      let moved = [];
      if (sm.moveTabsToWorkspace) {
        sm.moveTabsToWorkspace(tabs, w.uuid);
        moved = tabs.map(tabId);
      } else if (sm.moveTabToWorkspace) {
        for (const tab of tabs) {
          sm.moveTabToWorkspace(tab, w.uuid);
          moved.push(tabId(tab));
        }
      } else {
        for (const tab of tabs) tab.setAttribute("zen-workspace-id", w.uuid);
        moved = tabs.map(tabId);
      }
      if (sm._allStoredTabs) delete sm._allStoredTabs;
      return { workspaceId: w.uuid, workspaceName: w.name, moved, missing };
    }

    case "activate_workspace": {
      if (!sm) throw new Error("gZenWorkspaces is not available");
      const w = resolveWorkspace(params.workspace);
      if (!w) throw new Error(`workspace not found: ${params.workspace}`);
      if (sm.changeWorkspaceWithID) {
        await sm.changeWorkspaceWithID(w.uuid);
      } else if (sm.changeWorkspace) {
        await sm.changeWorkspace(w);
      } else {
        throw new Error("no workspace switching method found; run introspect");
      }
      return { activated: w.uuid, name: w.name };
    }

    case "open_tab": {
      if (!gb) throw new Error("gBrowser is not available");
      if (!params.url) throw new Error("url is required");
      const options = { inBackground: params.in_background === true };
      if (Number.isInteger(params.container_id)) {
        options.userContextId = params.container_id;
      }
      if (params.workspace && sm) {
        const w = resolveWorkspace(params.workspace);
        if (!w) throw new Error(`workspace not found: ${params.workspace}`);
        // Zen's addTab honours this directly and avoids a follow-up move.
        options.zenWorkspaceId = w.uuid;
      }
      const add = gb.addWebTab || gb.addTab;
      const tab = add.call(gb, String(params.url), options);
      if (!tab) throw new Error("addTab returned no tab (Zen routing may have consumed it)");
      if (sm && sm._allStoredTabs) delete sm._allStoredTabs;
      return tabInfo(tab);
    }

    case "close_tab": {
      if (!gb) throw new Error("gBrowser is not available");
      if (!params.tab_id) throw new Error("tab_id is required");
      const tab = findTab(params.tab_id);
      if (!tab) return { closed: false, error: "tab not found" };
      gb.removeTab(tab);
      if (sm && sm._allStoredTabs) delete sm._allStoredTabs;
      return { closed: true, id: params.tab_id };
    }

    default:
      throw new Error(`unknown command: ${command}`);
  }
}

// ---------------------------------------------------------------- poll loop

async function pollOnce() {
  if (!started) return;
  try {
    const response = await request(
      `/poll?client=${encodeURIComponent(CLIENT)}`
    );
    for (const cmd of response.commands || []) {
      let payload;
      try {
        const result = await execute(cmd.command, cmd.params || {});
        payload = { id: cmd.id, ok: true, result: result === undefined ? null : result };
      } catch (e) {
        payload = {
          id: cmd.id,
          ok: false,
          error: (e && e.stack) ? String(e.stack) : String(e),
        };
      }
      try {
        await request("/result", {
          method: "POST",
          body: JSON.stringify(payload),
        });
      } catch (e) {
        warn("failed to post result", e);
      }
    }
  } catch (e) {
    // broker not running (yet) — stay quiet, try again next tick
  }
}

async function becomeReady() {
  const timeout = new Promise(resolve => setTimeout(resolve, 15000));
  try {
    if (typeof UC_API !== "undefined" && UC_API.Runtime && UC_API.Runtime.startupFinished) {
      await Promise.race([UC_API.Runtime.startupFinished(), timeout]);
    }
    const sm = spaces();
    if (sm && sm.promiseInitialized) {
      await Promise.race([sm.promiseInitialized, timeout]);
    }
  } catch (e) {
    warn("startup wait failed", e);
  }
  started = true;
  log("ready as", CLIENT);
  mark("ready as " + CLIENT);
  setInterval(() => {
    pollOnce().catch(e => warn("poll error", e));
  }, POLL_MS);
  pollOnce().catch(() => {});
}

if (typeof UC_API !== "undefined" && UC_API.Runtime && UC_API.Runtime.startupFinished) {
  UC_API.Runtime.startupFinished().then(becomeReady).catch(e => warn("startup failed", e));
} else {
  becomeReady();
}
