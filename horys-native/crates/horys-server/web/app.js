'use strict';

const grid = document.querySelector('#grid');
const summary = document.querySelector('#summary');
const selectedName = document.querySelector('#selectedName');
const recList = document.querySelector('#recList');

let cameras = [];      // [{name, status, hls_ready}]
let selected = null;   // nome da câmera selecionada
let cards = new Map(); // nome -> {card, video, hls, attached}

const enc = encodeURIComponent;

function hlsUrl(name) { return `/cameras/${enc(name)}/hls/stream.m3u8`; }

function stateLabel(status, hlsReady) {
  const s = status && status.state;
  if (s === 'streaming') return hlsReady ? 'Ao vivo' : 'Conectando vídeo';
  if (s === 'connecting') return 'Conectando';
  if (s === 'retrying') return 'Reconectando';
  if (s === 'failed') return 'Offline';
  return '—';
}

function stateClass(status, hlsReady) {
  const s = status && status.state;
  if (s === 'streaming') return hlsReady ? 'online' : 'retrying';
  if (s === 'retrying') return 'retrying';
  if (s === 'failed') return 'failed';
  return '';
}

function ensureCard(name) {
  if (cards.has(name)) return cards.get(name);
  const card = document.createElement('article');
  card.className = 'camera';
  card.innerHTML = `
    <video muted autoplay playsinline></video>
    <div class="empty">Aguardando vídeo</div>
    <div class="meta">
      <b class="name"></b>
      <span class="state"><i></i><em></em></span>
    </div>`;
  card.querySelector('.name').textContent = name;
  card.onclick = () => select(name);
  grid.append(card);
  const video = card.querySelector('video');
  video.addEventListener('timeupdate', () => { card.querySelector('.empty').hidden = true; });
  const entry = { card, video, hls: null, attached: false };
  cards.set(name, entry);
  return entry;
}

function attachStream(entry, name) {
  if (entry.attached) return;
  entry.attached = true;
  const { video } = entry;
  const url = hlsUrl(name);
  // Chromium on Windows may report "maybe" for native HLS even though its
  // media pipeline cannot demux an HLS playlist. Prefer hls.js whenever its
  // MediaSource implementation is available and keep native HLS as the
  // fallback for Safari.
  if (typeof Hls !== 'undefined' && Hls.isSupported()) {
    const h = new Hls({ liveSyncDurationCount: 2, liveMaxLatencyDurationCount: 6, lowLatencyMode: true });
    h.loadSource(url);
    h.attachMedia(video);
    h.on(Hls.Events.MANIFEST_PARSED, () => video.play().catch(() => {}));
    h.on(Hls.Events.ERROR, (_e, data) => {
      // Em erro fatal de rede, deixa o hls.js tentar recuperar; se não der,
      // marca para reanexar no próximo ciclo.
      if (data && data.fatal) { try { h.destroy(); } catch (_) {} entry.hls = null; entry.attached = false; }
    });
    entry.hls = h;
  } else if (video.canPlayType('application/vnd.apple.mpegurl')) {
    video.src = url;
    video.play().catch(() => {});
  }
}

function select(name) {
  selected = name;
  cards.forEach((entry, key) => entry.card.classList.toggle('selected', key === name));
  selectedName.textContent = name;
  loadRecordings();
}

async function refresh() {
  let list;
  try {
    const r = await fetch('/api/cameras');
    list = await r.json();
  } catch (_) {
    summary.textContent = 'Servidor indisponível';
    return;
  }
  cameras = list;
  let online = 0;
  for (const cam of cameras) {
    const entry = ensureCard(cam.name);
    const cls = stateClass(cam.status, cam.hls_ready);
    const stateEl = entry.card.querySelector('.state');
    stateEl.className = 'state' + (cls ? ' ' + cls : '');
    entry.card.querySelector('.state em').textContent = stateLabel(cam.status, cam.hls_ready);
    if (cls === 'online') online++;
    if (cam.hls_ready) attachStream(entry, cam.name);
  }
  summary.textContent = `${online} de ${cameras.length} ao vivo`;
  if (selected === null && cameras.length) select(cameras[0].name);
}

// ---- PTZ (pressione e segure) ----
async function ptz(dir) {
  if (!selected) return;
  await fetch(`/cameras/${enc(selected)}/ptz/${dir}`, { method: 'POST' }).catch(() => {});
}
document.querySelectorAll('[data-dir]').forEach((b) => {
  const d = b.dataset.dir;
  if (d === 'stop') { b.onclick = () => ptz('stop'); return; }
  b.onpointerdown = (e) => { e.preventDefault(); b.classList.add('active'); ptz(d); };
  const stop = (e) => { e.preventDefault(); b.classList.remove('active'); ptz('stop'); };
  b.onpointerup = stop;
  b.onpointercancel = stop;
  b.onpointerleave = (e) => { if (e.buttons) stop(e); };
});
window.addEventListener('blur', () => { ptz('stop').catch(() => {}); });

// ---- Gravações ----
function fmtTime(unix) {
  if (!unix) return '—';
  const d = new Date(unix * 1000);
  return d.toLocaleString('pt-BR', { dateStyle: 'short', timeStyle: 'medium' });
}
function fmtSize(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
async function loadRecordings() {
  if (!selected) return;
  recList.innerHTML = '<p class="muted">Carregando…</p>';
  let items;
  try {
    const r = await fetch(`/cameras/${enc(selected)}/recordings`);
    if (!r.ok) throw new Error();
    items = await r.json();
  } catch (_) {
    recList.innerHTML = '<p class="muted">Gravação não está ativada para esta câmera.</p>';
    return;
  }
  if (!items.length) { recList.innerHTML = '<p class="muted">Nenhuma gravação ainda.</p>'; return; }
  recList.innerHTML = '';
  for (const it of items) {
    const row = document.createElement('div');
    row.className = 'rec-row';
    const href = `/cameras/${enc(selected)}/recordings/${enc(it.file)}`;
    row.innerHTML = `
      <span class="when">${fmtTime(it.modified)}</span>
      <span class="size">${fmtSize(it.bytes)}</span>
      <span class="actions">
        <a href="${href}" target="_blank" rel="noopener">assistir</a>
        <a href="${href}" download>baixar</a>
      </span>`;
    recList.append(row);
  }
}
document.querySelector('#refreshRec').onclick = loadRecordings;

refresh();
setInterval(refresh, 2500);
setInterval(() => { if (selected) loadRecordings(); }, 15000);
