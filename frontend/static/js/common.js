// Shared FullStock frontend utilities (CSRF fetch wrapper, sanitizing, badges, nav & theme)
(function() {
  const csrfMeta = document.querySelector('meta[name="csrf-token"]');
  const CSRF_TOKEN = csrfMeta ? csrfMeta.content : '';
  const _origFetch = window.fetch;
  window.fetch = function(url, opts) {
    opts = opts || {};
    if (opts.method && opts.method.toUpperCase() !== 'GET') {
      opts.headers = Object.assign({}, opts.headers || {}, { 'X-CSRFToken': CSRF_TOKEN });
    }
    return _origFetch.call(this, url, opts);
  };
})();

const _HTML_ESC = {
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
};
function sanitize(str) {
  return str == null ? '' : String(str).replace(/[&<>"']/g, ch => _HTML_ESC[ch]);
}

async function postJson(url, body) {
  const res = await fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body)
  });
  return res.json();
}

const SEV_ORDER = { critical: 0, warning: 1, info: 2, ok: 3 };
const SEV_BADGE = {
  critical: '<span class="ib-badge-critical">Critical</span>',
  warning:  '<span class="ib-badge-warning">Low stock</span>',
  info:     '<span class="ib-badge-info">Notice</span>',
  ok:       '<span class="ib-badge-ok">Healthy</span>'
};

function formatMoney(val) {
  const v = Number(val) || 0;
  return v >= 1000000 ? '$' + (v / 1000000).toFixed(2) + 'M'
       : v >= 1000    ? '$' + (v / 1000).toFixed(1) + 'K'
       : '$' + v.toFixed(2);
}

function trendStyle(val) {
  return val > 0 ? 'color: var(--telemetry-green); font-weight: 600;'
       : val < 0 ? 'color: var(--accent-hazard); font-weight: 600;'
       : 'color: var(--fg-muted);';
}

function syncThemeLabel() {
  const isDark = document.documentElement.classList.contains('dark');
  const text = isDark ? 'Dark' : 'Light';
  document.querySelectorAll('.theme-label, #themeArchetypeLabel').forEach(el => {
    el.textContent = text;
  });
  document.querySelectorAll('[data-theme-toggle]').forEach(btn => {
    btn.setAttribute('aria-pressed', String(isDark));
  });
}

const _VALID_NAV_TABS = new Set(['dashboard', 'stocks', 'analytics', 'audit', 'add-item']);

window.setActiveNavTab = function setActiveNavTab(tab) {
  document.querySelectorAll('.ib-nav-link').forEach(el => {
    el.classList.remove('nav-active');
    el.removeAttribute('aria-current');
  });
  if (!tab) return;
  const el = document.getElementById('nav-' + tab);
  if (el) {
    el.classList.add('nav-active');
    el.setAttribute('aria-current', 'page');
  }
};

function _resolveNavTab() {
  const hashTab = window.location.hash ? window.location.hash.slice(1) : '';
  if (_VALID_NAV_TABS.has(hashTab)) return hashTab;
  const initialTab = document.body && document.body.dataset ? document.body.dataset.initialTab : '';
  if (_VALID_NAV_TABS.has(initialTab)) return initialTab;
  const navMap = {
    '/dashboard': 'dashboard',
    '/': 'dashboard',
    '/stocks': 'stocks',
    '/analytics': 'analytics',
    '/audit': 'audit',
    '/add-item': 'add-item'
  };
  return navMap[window.location.pathname] || null;
}

document.addEventListener('DOMContentLoaded', () => {
  window.setActiveNavTab(_resolveNavTab());
  window.addEventListener('hashchange', () => {
    const hashTab = window.location.hash ? window.location.hash.slice(1) : '';
    if (_VALID_NAV_TABS.has(hashTab)) window.setActiveNavTab(hashTab);
  });

  syncThemeLabel();

  document.querySelectorAll('[data-theme-toggle]').forEach(btn => {
    btn.addEventListener('click', () => {
      document.documentElement.classList.toggle('dark');
      const isDark = document.documentElement.classList.contains('dark');
      const mode = isDark ? 'dark' : 'light';
      try { localStorage.setItem('theme', mode); } catch (e) {}
      syncThemeLabel();
      window.dispatchEvent(new CustomEvent('fullstock:theme-changed', { detail: { mode } }));
    });
  });
});

// Shared action/confirmation modal
let _activeModalHandler = null;
let _modalEscBound = false;
let _modalReturnFocus = null;

function closeActionModal() {
  const modal = document.getElementById('ib-action-modal');
  if (modal) modal.classList.add('hidden');
  _activeModalHandler = null;
  if (_modalReturnFocus && typeof _modalReturnFocus.focus === 'function') {
    _modalReturnFocus.focus();
  }
  _modalReturnFocus = null;
}

function showActionModal(opts) {
  _modalReturnFocus = document.activeElement;
  let modal = document.getElementById('ib-action-modal');
  if (!modal) {
    modal = document.createElement('div');
    modal.id = 'ib-action-modal';
    modal.className = 'fixed inset-0 z-50 hidden flex items-center justify-center p-4';
    modal.innerHTML = `
      <div class="absolute inset-0" style="background-color: rgba(12, 13, 13, 0.65);" data-modal-close></div>
      <div role="dialog" aria-modal="true" aria-labelledby="ib-modal-title"
           class="relative ib-frame ib-frame-monolith w-full max-w-md overflow-hidden">
        <div class="ib-panel-header">
          <h3 id="ib-modal-title" class="ib-section-title"></h3>
          <button type="button" data-modal-close class="ib-btn-secondary" style="padding: 4px 9px;" aria-label="Close modal">
            <svg class="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
              <path stroke-linecap="round" stroke-linejoin="round" d="M6 18L18 6M6 6l12 12"/>
            </svg>
          </button>
        </div>
        <div class="p-5 space-y-4">
          <p id="ib-modal-subtitle" class="m-0 ib-body-copy" style="color: var(--fg-muted);"></p>
          <div id="ib-modal-input-wrap" class="hidden">
            <label id="ib-modal-input-label" class="block ib-mono mb-1.5" style="color: var(--fg-secondary);" for="ib-modal-input"></label>
            <input type="number" step="1" id="ib-modal-input" class="ib-input ib-data-num" placeholder="0">
          </div>
          <div id="ib-modal-error" class="hidden p-3 ib-mono ib-alert-error" role="alert"></div>
        </div>
        <div class="px-5 py-3.5 flex gap-2.5 justify-end" style="background-color: var(--bg-panel); border-top: 1px solid var(--border-grid);">
          <button type="button" data-modal-close class="ib-btn-secondary">Cancel</button>
          <button type="button" id="ib-modal-confirm" class="ib-btn-primary"></button>
        </div>
      </div>`;
    document.body.appendChild(modal);
    modal.querySelectorAll('[data-modal-close]').forEach(el => el.addEventListener('click', closeActionModal));
    modal.querySelector('#ib-modal-confirm').addEventListener('click', () => {
      if (_activeModalHandler) _activeModalHandler();
    });
    modal.querySelector('#ib-modal-input').addEventListener('keydown', e => {
      if (e.key === 'Enter' && _activeModalHandler) {
        e.preventDefault();
        _activeModalHandler();
      }
    });
    if (!_modalEscBound) {
      document.addEventListener('keydown', e => {
        if (e.key === 'Escape' && !modal.classList.contains('hidden')) closeActionModal();
      });
      _modalEscBound = true;
    }
  }

  const titleEl   = document.getElementById('ib-modal-title');
  const subEl     = document.getElementById('ib-modal-subtitle');
  const wrapEl    = document.getElementById('ib-modal-input-wrap');
  const labelEl   = document.getElementById('ib-modal-input-label');
  const inputEl   = document.getElementById('ib-modal-input');
  const errEl     = document.getElementById('ib-modal-error');
  const confirmEl = document.getElementById('ib-modal-confirm');

  titleEl.textContent = opts.title || 'Confirm action';
  subEl.textContent   = opts.subtitle || '';
  subEl.classList.toggle('hidden', !opts.subtitle);

  if (opts.initialError) {
    errEl.textContent = opts.initialError;
    errEl.classList.remove('hidden');
  } else {
    errEl.textContent = '';
    errEl.classList.add('hidden');
  }

  const hasInput = Boolean(opts.inputLabel);
  wrapEl.classList.toggle('hidden', !hasInput);
  if (hasInput) {
    labelEl.textContent = opts.inputLabel;
    inputEl.value = opts.initialValue != null ? String(opts.initialValue) : '';
    inputEl.min = opts.min != null ? String(opts.min) : '1';
    if (opts.max != null) inputEl.max = String(opts.max);
    else inputEl.removeAttribute('max');
  }

  confirmEl.textContent = opts.confirmLabel || 'Confirm';
  confirmEl.className = opts.danger ? 'ib-btn-hazard' : 'ib-btn-primary';
  confirmEl.disabled = false;

  _activeModalHandler = async () => {
    let qty = null;
    if (hasInput) {
      const minVal = opts.min != null ? opts.min : 1;
      const raw = inputEl.value.trim();
      const num = Number(raw);
      if (!raw || !Number.isInteger(num) || num < minVal || (opts.max != null && num > opts.max)) {
        errEl.textContent = opts.max != null
          ? `Please enter a whole number between ${minVal} and ${opts.max}.`
          : `Please enter a whole number of at least ${minVal}.`;
        errEl.classList.remove('hidden');
        inputEl.focus();
        return;
      }
      qty = num;
    }
    errEl.classList.add('hidden');
    confirmEl.disabled = true;
    try {
      const errMsg = opts.onSubmit ? await opts.onSubmit(qty) : null;
      if (errMsg) {
        errEl.textContent = errMsg;
        errEl.classList.remove('hidden');
        confirmEl.disabled = false;
      } else {
        closeActionModal();
      }
    } catch (e) {
      errEl.textContent = (e && e.message) ? e.message : 'Request could not be completed.';
      errEl.classList.remove('hidden');
      confirmEl.disabled = false;
    }
  };

  modal.classList.remove('hidden');
  if (hasInput) setTimeout(() => inputEl.focus(), 0);
  else setTimeout(() => confirmEl.focus(), 0);
}

let _html5QrcodePromise = null;
function loadHtml5Qrcode() {
  if (window.Html5QrcodeScanner) return Promise.resolve();
  if (!_html5QrcodePromise) {
    _html5QrcodePromise = new Promise((resolve, reject) => {
      const s = document.createElement('script');
      s.src = 'https://unpkg.com/html5-qrcode';
      s.async = true;
      s.onload = () => resolve();
      s.onerror = () => {
        _html5QrcodePromise = null;
        reject(new Error('Failed to load barcode scanner library.'));
      };
      document.head.appendChild(s);
    });
  }
  return _html5QrcodePromise;
}
