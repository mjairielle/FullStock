// Unified hash-routed app shell controller for Overview, Stocks, Analytics, Audit, and Add Item
const VALID_TABS = new Set(['dashboard', 'stocks', 'analytics', 'audit', 'add-item']);
const TAB_TITLES = {
  'dashboard': 'Inventory Overview | FullStock',
  'stocks':    'Stock Registry | FullStock',
  'analytics': 'Analytics & EOQ | FullStock',
  'audit':     'Audit History | FullStock',
  'add-item':  'Add or Restock Item | FullStock'
};

let currentTab = 'dashboard';
let allStocks = [];
let stockById = new Map();

const loaded = {
  dashboard: false,
  stocks: false,
  analyticsOverview: false,
  audit: false
};
const dirty = {
  dashboard: false,
  stocks: false,
  analyticsOverview: false,
  audit: false
};

function markDirty(tabs) {
  tabs.forEach(t => { if (t in dirty) dirty[t] = true; });
}

function getEl(id) {
  return document.getElementById(id);
}

// ── Shared Stock Cache Loader ───────────────────────────────────
let _stocksInFlight = null;
let analyticsInventoryDirty = true;

function setSharedStocks(rows) {
  allStocks = Array.isArray(rows) ? rows : [];
  stockById = new Map(allStocks.map(s => [s.sku_id, s]));
  loaded.stocks = true;
  dirty.stocks = false;
  analyticsInventoryDirty = true;
  updateStocksStats();
  applyStocksFilters();
  populateRestockSelect();
  if (currentTab === 'analytics' && analyticsTab === 'inventory') {
    applyAnalyticsInventoryData();
  }
}

async function ensureStocksLoaded(force) {
  if (!force && loaded.stocks && !dirty.stocks) return allStocks;
  if (_stocksInFlight) return _stocksInFlight;
  _stocksInFlight = (async () => {
    const res = await fetch('/api/stocks');
    if (!res.ok) throw new Error('HTTP error');
    const data = await res.json();
    setSharedStocks(data);
    return allStocks;
  })();
  try {
    return await _stocksInFlight;
  } finally {
    _stocksInFlight = null;
  }
}

// ── Router & Tab Activation ─────────────────────────────────────
function stopActiveScanners() {
  if (html5QrcodeScanner) {
    try { html5QrcodeScanner.clear(); } catch (_) {}
    html5QrcodeScanner = null;
    const sc = getEl('scanner-container');
    if (sc) sc.classList.add('hidden');
  }
  if (html5QrcodeScannerRestock) {
    try { html5QrcodeScannerRestock.clear(); } catch (_) {}
    html5QrcodeScannerRestock = null;
    const scr = getEl('scanner-container-restock');
    if (scr) scr.classList.add('hidden');
  }
}

function activateTab(tab) {
  if (!VALID_TABS.has(tab)) tab = 'dashboard';
  if (tab !== currentTab) {
    closeAllKebabs();
    stopActiveScanners();
  }
  currentTab = tab;

  VALID_TABS.forEach(t => {
    const el = getEl('view-' + t);
    if (el) el.classList.toggle('hidden', t !== tab);
  });

  document.title = TAB_TITLES[tab] || 'FullStock';
  if (typeof window.setActiveNavTab === 'function') {
    window.setActiveNavTab(tab);
  }

  if (tab === 'dashboard') {
    if (!loaded.dashboard || dirty.dashboard) {
      fetchDashboardAndRender();
    }
  } else if (tab === 'stocks') {
    if (!loaded.stocks || dirty.stocks) {
      fetchStocksTab();
    }
  } else if (tab === 'analytics') {
    onEnterAnalyticsTab();
  } else if (tab === 'audit') {
    if (!loaded.audit || dirty.audit) {
      fetchAuditLogs();
    }
  } else if (tab === 'add-item') {
    if (addItemTab === 'restock' && (!loaded.stocks || dirty.stocks)) {
      loadRestockOptions();
    } else if (addItemTab === 'restock') {
      populateRestockSelect();
    }
  }
}

function syncRouteFromHash() {
  const hashTab = window.location.hash ? window.location.hash.slice(1) : '';
  if (VALID_TABS.has(hashTab)) {
    activateTab(hashTab);
  }
}

// ── VIEW 1: DASHBOARD (OVERVIEW) ────────────────────────────────
function fmtTime(ts) {
  return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

function renderDashboardCards(s) {
  getEl('kpi-total-skus').textContent = (s.total_skus ?? 0).toLocaleString();
  getEl('kpi-critical').textContent   = (s.critical ?? 0).toLocaleString();
  getEl('kpi-warning').textContent    = (s.warning ?? 0).toLocaleString();
  getEl('kpi-stock-value').textContent = formatMoney(s.total_stock_value);
  getEl('critical-badge').textContent = (s.critical ?? 0) + ' critical';
}

function renderDashboardTable(alerts) {
  const tbody = getEl('alertsBody');
  if (!alerts.length) {
    tbody.innerHTML = '<tr><td colspan="7" class="py-10 text-center ib-body-copy" style="color: var(--fg-muted);">All inventory items are well stocked. No active alerts.</td></tr>';
    getEl('lastRefreshed').textContent = fmtTime(new Date());
    return;
  }
  const sorted = [...alerts].sort((a, b) => (SEV_ORDER[a.severity] ?? 4) - (SEV_ORDER[b.severity] ?? 4));

  tbody.innerHTML = sorted.map(a => {
    const trendPfx = a.trend_14d > 0 ? '+' : '';
    const buyCell = a.should_buy
      ? `<button onclick="quickRestock('${sanitize(a.sku_id)}', ${a.qty_to_buy})" type="button" class="ib-btn-primary" style="padding: 5px 11px;">Restock +${a.qty_to_buy}</button>`
      : (a.severity === 'critical' || a.severity === 'warning')
        ? '<a href="#add-item" class="ib-btn-secondary" style="padding: 5px 11px;">Restock</a>'
        : '<a href="#stocks" class="ib-btn-secondary" style="padding: 5px 11px;">Inspect</a>';
    const lowFlag = a.low_demand_flag
      ? ' <span class="ib-mono ml-1.5" style="color: var(--fg-muted);">(Slow velocity)</span>'
      : '';
    const cov = (a.days_of_cover === undefined || a.days_of_cover === 999) ? 'N/A' : `${a.days_of_cover} days`;
    return `
    <tr>
      <td>
        <div class="font-semibold" style="color: var(--fg-ink);">${sanitize(a.product_name)}${lowFlag}</div>
        ${a.sku_id ? `<div class="ib-code mt-0.5" style="color: var(--fg-muted);">${sanitize(a.sku_id)}</div>` : ''}
      </td>
      <td class="text-right ib-data-num font-semibold">${a.qty_on_hand ?? 0}</td>
      <td class="text-right ib-data-num" style="color: var(--fg-muted);">${a.rop ?? 0}</td>
      <td class="text-right ib-data-num" style="color: var(--fg-secondary);">${cov}</td>
      <td class="text-right ib-data-num" style="${trendStyle(a.trend_14d)}">${trendPfx}${a.trend_14d !== undefined ? a.trend_14d + '%' : '0%'}</td>
      <td class="text-center">${SEV_BADGE[a.severity] ?? SEV_BADGE.info}</td>
      <td class="text-right">${buyCell}</td>
    </tr>`;
  }).join('');
  getEl('lastRefreshed').textContent = fmtTime(new Date());
}

function renderLowStockPanel(alerts) {
  const panel = getEl('lowStockPanel');
  const actionable = alerts.filter(a => a.severity === 'critical' || a.severity === 'warning').slice(0, 12);
  if (!actionable.length) {
    panel.innerHTML = '<div class="px-5 py-10 text-center ib-body-copy" style="color: var(--fg-muted);">All stock thresholds are within healthy limits.</div>';
    return;
  }
  panel.innerHTML = actionable.map(a => {
    const isC = a.severity === 'critical';
    const statusColor = isC ? 'var(--accent-hazard)' : 'var(--accent-warn)';
    return `
    <div class="px-5 py-3.5 flex items-center justify-between gap-3" style="border-bottom: 1px solid var(--border-subtle);">
      <div class="min-w-0">
        <p class="font-semibold ib-body-copy truncate m-0" style="color: var(--fg-ink);">${sanitize(a.product_name)}</p>
        <p class="ib-mono m-0 mt-0.5" style="color: var(--fg-muted);"><span class="font-semibold" style="color: ${statusColor};">${a.qty_on_hand} left</span> · ROP ${a.rop ?? 0}</p>
      </div>
      <a href="#stocks" class="ib-btn-secondary shrink-0" style="padding: 5px 11px;">Manage</a>
    </div>`;
  }).join('');
}

function quickRestock(skuId, qty) {
  showActionModal({
    title: 'Confirm restock order',
    subtitle: `Add ${qty} units to SKU ${skuId}?`,
    confirmLabel: `Restock +${qty} units`,
    onSubmit: async () => {
      const data = await postJson('/api/sku/restock', {
        sku_id: skuId,
        qty_to_add: qty
      });
      if (data.status === 'ok') {
        markDirty(['dashboard', 'stocks', 'analyticsOverview', 'audit']);
        await fetchDashboardAndRender();
        return null;
      }
      return 'Failed to restock: ' + (data.error || 'Unknown error');
    }
  });
}

async function fetchDashboardAndRender() {
  try {
    const [summaryRes, alertsRes] = await Promise.all([
      fetch('/api/summary'),
      fetch('/api/alerts')
    ]);
    if (!summaryRes.ok || !alertsRes.ok) throw new Error('HTTP error');
    const [summary, alerts] = await Promise.all([summaryRes.json(), alertsRes.json()]);
    renderDashboardCards(summary);
    renderDashboardTable(alerts);
    renderLowStockPanel(alerts);
    loaded.dashboard = true;
    dirty.dashboard = false;
  } catch (e) {
    console.error('Fetch error', e);
    getEl('alertsBody').innerHTML = `
      <tr>
        <td colspan="7" class="py-10 text-center">
          <p class="ib-body-copy m-0 mb-3" style="color: var(--accent-hazard);">Could not load inventory alerts.</p>
          <button type="button" onclick="fetchDashboardAndRender()" class="ib-btn-secondary">Retry</button>
        </td>
      </tr>`;
    getEl('lowStockPanel').innerHTML =
      '<div class="px-5 py-8 text-center ib-mono" style="color: var(--fg-muted);">Unable to check stock thresholds.</div>';
  }
}

async function onRefresh() {
  const btn  = getEl('refreshBtn');
  const icon = getEl('refreshIcon');
  btn.disabled = true;
  icon.classList.add('animate-spin');
  try {
    const res = await fetch('/api/refresh', { method: 'POST' });
    if (!res.ok) throw new Error('Refresh failed');
    markDirty(['dashboard', 'stocks', 'analyticsOverview', 'audit']);
    await fetchDashboardAndRender();
  } catch (e) {
    console.error('Refresh error', e);
  } finally {
    btn.disabled = false;
    icon.classList.remove('animate-spin');
  }
}

// ── VIEW 2: STOCK REGISTRY ──────────────────────────────────────
let html5QrcodeScanner = null;
let _editReturnFocus = null;

function updateStocksStats() {
  let totalVal = 0;
  let lowCnt = 0;
  for (const s of allStocks) {
    totalVal += (s.qty_on_hand || 0) * (s.unit_cost || 0);
    if (s.severity === 'critical' || s.severity === 'warning') lowCnt++;
  }
  getEl('stat-valuation').textContent = formatMoney(totalVal);
  getEl('stat-low').textContent = lowCnt;
  getEl('stat-total').textContent = allStocks.length;
}

async function fetchStocksTab() {
  try {
    await ensureStocksLoaded(true);
  } catch (e) {
    console.error('Failed to fetch stocks', e);
    getEl('stocksBody').innerHTML = `
      <tr>
        <td colspan="9" class="py-10 text-center">
          <p class="ib-body-copy m-0 mb-3" style="color: var(--accent-hazard);">Could not load stock registry.</p>
          <button type="button" onclick="fetchStocksTab()" class="ib-btn-secondary">Retry</button>
        </td>
      </tr>`;
  }
}

function applyStocksFilters() {
  const term   = getEl('searchInput').value.toLowerCase();
  const status = getEl('filterStatus').value;
  const sort   = getEl('sortBy').value;

  const filtered = allStocks.filter(s => {
    const matchSearch = !term ||
      (s.product_name || '').toLowerCase().includes(term) ||
      (s.category     || '').toLowerCase().includes(term) ||
      (s.sku_id       || '').toLowerCase().includes(term);
    const matchStatus = !status || s.severity === status;
    return matchSearch && matchStatus;
  });

  filtered.sort((a, b) => {
    switch (sort) {
      case 'name':      return (a.product_name || '').localeCompare(b.product_name || '');
      case 'qty_asc':   return (a.qty_on_hand ?? 0) - (b.qty_on_hand ?? 0);
      case 'qty_desc':  return (b.qty_on_hand ?? 0) - (a.qty_on_hand ?? 0);
      case 'cost_desc': return (b.unit_cost ?? 0) - (a.unit_cost ?? 0);
      default:          return (SEV_ORDER[a.severity] ?? 4) - (SEV_ORDER[b.severity] ?? 4);
    }
  });

  renderStocksTable(filtered);
}

function renderStocksTable(stocks) {
  const tbody = getEl('stocksBody');
  if (!stocks.length) {
    tbody.innerHTML = '<tr><td colspan="9" class="py-10 text-center ib-body-copy" style="color: var(--fg-muted);">No matching SKU records found. Try adjusting your search or status filter.</td></tr>';
  } else {
    tbody.innerHTML = stocks.map(s => {
      const trendPfx = s.trend_14d > 0 ? '+' : '';
      const cov = (s.days_of_cover === undefined || s.days_of_cover === 999) ? 'N/A' : `${s.days_of_cover} days`;
      const sid = sanitize(s.sku_id);
      return `
      <tr>
        <td>
          <p class="font-semibold m-0" style="color: var(--fg-ink);">${sanitize(s.product_name)}</p>
          <p class="ib-code m-0 mt-0.5" style="color: var(--fg-muted);">${sid}</p>
        </td>
        <td class="ib-mono" style="color: var(--fg-secondary);">${sanitize(s.category) || 'Uncategorized'}</td>
        <td class="text-right ib-data-num">$${(s.unit_cost || 0).toFixed(2)}</td>
        <td class="text-right ib-data-num font-semibold">${s.qty_on_hand}</td>
        <td class="text-right ib-data-num" style="color: var(--fg-muted);">${s.rop ?? 0}</td>
        <td class="text-right ib-data-num" style="color: var(--fg-secondary);">${cov}</td>
        <td class="text-right ib-data-num" style="${trendStyle(s.trend_14d)}">${trendPfx}${s.trend_14d !== undefined ? s.trend_14d + '%' : '0%'}</td>
        <td class="text-center">${SEV_BADGE[s.severity] ?? SEV_BADGE.info}</td>
        <td class="text-right">
          <div class="relative inline-block" data-kebab>
            <button onclick="toggleKebab(this)" type="button" aria-haspopup="menu" aria-expanded="false" class="ib-btn-secondary" style="padding: 5px 10px;">
              <span>Actions</span>
              <svg class="w-3.5 h-3.5" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
                <path stroke-linecap="round" stroke-linejoin="round" d="M19 9l-7 7-7-7"/>
              </svg>
            </button>
            <div role="menu" class="kebab-menu hidden fixed z-40 ib-frame w-44 p-1" style="box-shadow: 4px 4px 0 var(--border-strong);">
              <button onclick="promptSell('${sid}')" type="button" role="menuitem" class="ib-menu-item">Record sale</button>
              <button onclick="promptRestock('${sid}')" type="button" role="menuitem" class="ib-menu-item">Restock item</button>
              <button onclick="openEditModal('${sid}')" type="button" role="menuitem" class="ib-menu-item">Edit details</button>
              <div class="my-1" style="height: 1px; background-color: var(--border-subtle);"></div>
              <button onclick="deleteSku('${sid}')" type="button" role="menuitem" class="ib-menu-item-danger">Delete item</button>
            </div>
          </div>
        </td>
      </tr>`;
    }).join('');
  }
  getEl('rowCount').textContent = `Showing ${stocks.length} of ${allStocks.length} items`;
}

function closeAllKebabs() {
  document.querySelectorAll('.kebab-menu').forEach(m => m.classList.add('hidden'));
  document.querySelectorAll('[data-kebab] > button').forEach(b => b.setAttribute('aria-expanded', 'false'));
}

function toggleKebab(btn) {
  const menu = btn.nextElementSibling;
  const wasHidden = menu.classList.contains('hidden');
  closeAllKebabs();
  if (!wasHidden) return;
  menu.classList.remove('hidden');
  btn.setAttribute('aria-expanded', 'true');
  const rect = btn.getBoundingClientRect();
  const menuW = menu.offsetWidth || 176;
  const menuH = menu.offsetHeight || 160;
  const openUp = (window.innerHeight - rect.bottom) < Math.max(180, menuH + 12) && rect.top > menuH;
  menu.style.left = Math.max(8, Math.min(window.innerWidth - menuW - 8, rect.right - menuW)) + 'px';
  menu.style.top = (openUp ? rect.top - menuH - 4 : rect.bottom + 4) + 'px';
}

async function _postSkuAction(url, payload) {
  const data = await postJson(url, payload);
  if (data.status === 'ok') {
    markDirty(['dashboard', 'stocks', 'analyticsOverview', 'audit']);
    await ensureStocksLoaded(true);
    return null;
  }
  return data.error || 'Operation failed.';
}

function promptSell(skuId) {
  closeAllKebabs();
  const s = stockById.get(skuId);
  const qtyOnHand = s ? (s.qty_on_hand ?? 0) : 0;
  const name = s ? `${s.product_name} (${skuId})` : skuId;
  if (qtyOnHand <= 0) {
    showActionModal({
      title: 'Record sale',
      subtitle: `${name} · Available on hand: 0`,
      confirmLabel: 'Close',
      initialError: 'No stock available to sell.',
      onSubmit: () => null
    });
    return;
  }
  showActionModal({
    title: 'Record sale',
    subtitle: `${name} · Available on hand: ${qtyOnHand}`,
    inputLabel: 'Quantity sold',
    min: 1,
    max: qtyOnHand,
    confirmLabel: 'Record sale',
    onSubmit: qty => _postSkuAction('/api/sku/sell', { sku_id: skuId, qty_to_sell: qty })
  });
}

function promptRestock(skuId) {
  closeAllKebabs();
  const s = stockById.get(skuId);
  const qtyOnHand = s ? (s.qty_on_hand ?? 0) : 0;
  const name = s ? `${s.product_name} (${skuId})` : skuId;
  showActionModal({
    title: 'Restock item',
    subtitle: `${name} · Current on hand: ${qtyOnHand}`,
    inputLabel: 'Quantity to add',
    min: 1,
    confirmLabel: 'Confirm restock',
    onSubmit: qty => _postSkuAction('/api/sku/restock', { sku_id: skuId, qty_to_add: qty })
  });
}

function deleteSku(skuId) {
  closeAllKebabs();
  const s = stockById.get(skuId);
  const name = s ? `${s.product_name} (${skuId})` : skuId;
  showActionModal({
    title: 'Delete item record',
    subtitle: `Permanently remove ${name} from this store? This action cannot be undone.`,
    confirmLabel: 'Delete item',
    danger: true,
    onSubmit: () => _postSkuAction('/api/sku/delete', { sku_id: skuId })
  });
}

function openEditModal(skuId) {
  _editReturnFocus = document.activeElement;
  closeAllKebabs();
  const s = stockById.get(skuId);
  if (!s) return;
  getEl('edit_sku_id').value       = s.sku_id;
  getEl('edit_product_name').value = s.product_name;
  getEl('edit_category').value     = s.category || '';
  getEl('edit_unit_cost').value    = s.unit_cost || 0;
  getEl('edit_qty').value          = s.qty_on_hand;
  const errEl = getEl('edit-error');
  errEl.textContent = '';
  errEl.classList.add('hidden');
  getEl('editModal').classList.remove('hidden');
  setTimeout(() => getEl('edit_product_name').focus(), 0);
}

function closeEditModal() {
  getEl('editModal').classList.add('hidden');
  if (_editReturnFocus && typeof _editReturnFocus.focus === 'function') {
    _editReturnFocus.focus();
  }
  _editReturnFocus = null;
}

async function submitEdit() {
  const errEl = getEl('edit-error');
  errEl.classList.add('hidden');
  const payload = {
    sku_id:       getEl('edit_sku_id').value,
    product_name: getEl('edit_product_name').value,
    category:     getEl('edit_category').value,
    unit_cost:    parseFloat(getEl('edit_unit_cost').value),
    qty_on_hand:  parseInt(getEl('edit_qty').value, 10)
  };
  try {
    const data = await postJson('/api/sku/update', payload);
    if (data.status === 'ok') {
      closeEditModal();
      markDirty(['dashboard', 'stocks', 'analyticsOverview', 'audit']);
      await ensureStocksLoaded(true);
    } else {
      errEl.textContent = 'Update failed: ' + (data.error || 'Unknown error');
      errEl.classList.remove('hidden');
    }
  } catch {
    errEl.textContent = 'Error updating SKU.';
    errEl.classList.remove('hidden');
  }
}

// ── VIEW 3: ANALYTICS & EOQ ─────────────────────────────────────
let analyticsTab = 'inventory';
let salesChartInstance = null;
let sawtoothChartInstance = null;
let currentPeriod = 30;
let lastSalesHistoryData = null;
let salesChartTheme = null;
let sawtoothChartTheme = null;
let _analyticsRetryTimer = null;

function getThemeMode() {
  return document.documentElement.classList.contains('dark') ? 'dark' : 'light';
}

function getThemeTokens() {
  const isDark = document.documentElement.classList.contains('dark');
  return {
    ink:      isDark ? '#F2F4F0' : '#0E0F0F',
    inkHover: isDark ? '#FF5A26' : '#E84C1E',
    fill:     isDark ? 'rgba(242, 244, 240, 0.08)' : 'rgba(14, 15, 15, 0.08)',
    muted:    isDark ? '#929891' : '#4E5250',
    grid:     isDark ? '#262A28' : '#C7CBC4',
    hazard:   isDark ? '#FF5A26' : '#E84C1E'
  };
}

function setPeriod(p) {
  currentPeriod = p;
  document.querySelectorAll('.period-btn').forEach(btn => {
    const active = parseInt(btn.dataset.period, 10) === p;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-pressed', String(active));
  });
  const tag = getEl('abc-period-tag');
  const col = getEl('abc-rev-col');
  if (tag) tag.textContent = `${p}d revenue`;
  if (col) col.textContent = `Revenue (${p}d)`;
  loadSalesChart();
  loadABC();
}

function renderSalesChartFromData(data) {
  if (!data || typeof Chart === 'undefined') return;
  if (currentTab !== 'analytics' || analyticsTab !== 'overview') return;
  const tokens = getThemeTokens();
  salesChartTheme = getThemeMode();
  const labels = data.dates.map(d => {
    const dt = new Date(d + 'T00:00:00');
    return dt.toLocaleDateString('en-US', { month: 'short', day: 'numeric' });
  });
  const ctx = getEl('salesChart').getContext('2d');
  if (salesChartInstance) salesChartInstance.destroy();
  salesChartInstance = new Chart(ctx, {
    type: 'bar',
    data: {
      labels,
      datasets: [{
        label: 'Units Sold',
        data: data.quantities,
        backgroundColor: tokens.ink,
        hoverBackgroundColor: tokens.inkHover,
        borderRadius: 0,
        borderSkipped: false
      }]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      plugins: { legend: { display: false } },
      scales: {
        y: {
          beginAtZero: true,
          grid: { color: tokens.grid },
          ticks: { color: tokens.muted, font: { family: "'Space Grotesk', sans-serif", size: 13 } }
        },
        x: {
          grid: { display: false },
          ticks: { color: tokens.muted, font: { family: "'Space Grotesk', sans-serif", size: 13 }, maxTicksLimit: 10 }
        }
      }
    }
  });
}

async function loadSalesChart() {
  try {
    const res = await fetch('/api/analytics/sales_history?period=' + currentPeriod);
    if (!res.ok) throw new Error('HTTP error');
    lastSalesHistoryData = await res.json();
    renderSalesChartFromData(lastSalesHistoryData);
  } catch (e) { console.error('Chart error:', e); }
}

async function loadForecasts() {
  const list = getEl('forecastList');
  try {
    const res = await fetch('/api/analytics/forecast');
    if (!res.ok) throw new Error('HTTP error');
    const data = await res.json();
    if (!data.length) {
      list.innerHTML = '<li class="px-5 py-6 text-center ib-body-copy" style="color: var(--fg-muted);">No demand forecast data available.</li>';
      return;
    }
    list.innerHTML = data.map(f => `
      <li class="px-5 py-3.5 flex items-start justify-between gap-4" style="border-bottom: 1px solid var(--border-subtle);">
        <div class="min-w-0">
          <p class="font-semibold ib-body-copy m-0" style="color: var(--fg-ink);">${sanitize(f.product_name)}
            <span class="ib-code ml-2" style="color: var(--fg-muted);">${sanitize(f.sku_id)}</span>
          </p>
          <p class="ib-body-copy mt-1 mb-0" style="color: var(--fg-muted);">${sanitize(f.message)}</p>
        </div>
        <span class="ib-code font-semibold shrink-0" style="color: var(--fg-ink);">${f.predicted_14d ?? 0} units / 14d</span>
      </li>`
    ).join('');
  } catch (e) {
    console.error('Forecast error:', e);
    list.innerHTML = '<li class="px-5 py-6 text-center ib-mono" style="color: var(--accent-hazard);">Failed to load demand forecast. <button type="button" onclick="loadForecasts()" class="ib-btn-secondary ml-2">Retry</button></li>';
  }
}

async function loadABC() {
  const tbody = getEl('abcBody');
  try {
    const res = await fetch('/api/analytics/abc?period=' + currentPeriod);
    if (!res.ok) throw new Error('HTTP error');
    const data = await res.json();
    if (!data.length) {
      tbody.innerHTML = '<tr><td colspan="3" class="py-8 text-center ib-body-copy" style="color: var(--fg-muted);">No revenue classification data available.</td></tr>';
      return;
    }
    tbody.innerHTML = data.map(item => {
      const badge =
        item.category === 'A' ? '<span class="ib-badge-ok">Class A</span>' :
        item.category === 'B' ? '<span class="ib-badge-info">Class B</span>' :
                                '<span class="ib-badge-warning">Class C</span>';
      return `
      <tr>
        <td class="font-semibold">${sanitize(item.product_name)}</td>
        <td class="text-right ib-data-num">$${item.revenue.toFixed(2)}</td>
        <td class="text-center">${badge}</td>
      </tr>`;
    }).join('');
  } catch (e) {
    console.error('ABC error:', e);
    tbody.innerHTML = '<tr><td colspan="3" class="py-8 text-center ib-mono" style="color: var(--accent-hazard);">Failed to load revenue tiers.</td></tr>';
  }
}

async function loadDeadStock() {
  const tbody = getEl('deadBody');
  try {
    const res = await fetch('/api/analytics/dead_stock');
    if (!res.ok) throw new Error('HTTP error');
    const data = await res.json();
    if (!data.length) {
      tbody.innerHTML = '<tr><td colspan="3" class="py-8 text-center ib-body-copy" style="color: var(--fg-muted);">No non-moving stock detected.</td></tr>';
      return;
    }
    tbody.innerHTML = data.map(item => `
      <tr>
        <td class="font-semibold">${sanitize(item.product_name)}</td>
        <td class="text-center ib-data-num font-semibold" style="color: var(--accent-warn);">${item.qty_on_hand} units</td>
        <td class="text-right ib-data-num">$${item.capital_tied_up.toFixed(2)}</td>
      </tr>`
    ).join('');
  } catch (e) {
    console.error('Dead stock error:', e);
    tbody.innerHTML = '<tr><td colspan="3" class="py-8 text-center ib-mono" style="color: var(--accent-hazard);">Failed to load inactive stock.</td></tr>';
  }
}

async function loadRiskCount() {
  try {
    const res = await fetch('/api/summary');
    if (!res.ok) throw new Error('HTTP error');
    const data = await res.json();
    getEl('risk-count').textContent = data.critical ?? 0;
  } catch (e) { console.error('Summary error:', e); }
}

function exportReport() {
  const csvEscape = val => {
    const str = String(val ?? '');
    const safe = /^[=+\-@\t\r]/.test(str) ? "'" + str : str;
    return '"' + safe.replace(/"/g, '""') + '"';
  };
  const rows = [['Product', 'Revenue', 'Class']];
  document.querySelectorAll('#abcBody tr').forEach(tr => {
    const cells = [...tr.querySelectorAll('td')].map(td => td.textContent.trim());
    if (cells.length === 3) rows.push(cells);
  });
  const csv  = rows.map(r => r.map(csvEscape).join(',')).join('\n');
  const blob = new Blob([csv], { type: 'text/csv' });
  const url  = URL.createObjectURL(blob);
  const a    = document.createElement('a');
  a.href     = url; a.download = 'fullstock_analytics.csv'; a.click();
  URL.revokeObjectURL(url);
}

async function loadAnalyticsOverview() {
  loaded.analyticsOverview = true;
  dirty.analyticsOverview = false;
  await Promise.all([
    loadSalesChart(),
    loadForecasts(),
    loadABC(),
    loadDeadStock(),
    loadRiskCount()
  ]);
}

function applyAnalyticsInventoryData() {
  analyticsInventoryDirty = false;
  const select = getEl('sku-select');
  const prevVal = select.value;
  if (!allStocks.length) {
    select.innerHTML = '<option value="">No items in this store</option>';
    getEl('inv-rop').textContent = '0 units';
    getEl('inv-eoq').textContent = '0 units';
    if (sawtoothChartInstance) { sawtoothChartInstance.destroy(); sawtoothChartInstance = null; }
    return;
  }
  select.innerHTML = allStocks.map(s =>
    `<option value="${sanitize(s.sku_id)}">${sanitize(s.product_name)} (${sanitize(s.sku_id)})</option>`
  ).join('');
  if (prevVal && stockById.has(prevVal)) select.value = prevVal;
  renderInventoryControl();
}

function renderInventoryControl() {
  const skuId = getEl('sku-select').value;
  const sku = stockById.get(skuId) || allStocks[0];
  if (!sku) return;

  getEl('inv-rop').textContent = (sku.rop ?? 0) + ' units';
  getEl('inv-eoq').textContent = (sku.eoq ?? 0) + ' units';

  if (currentTab !== 'analytics' || analyticsTab !== 'inventory') return;
  drawSawtooth(sku);
}

function drawSawtooth(sku) {
  if (typeof Chart === 'undefined') {
    if (!_analyticsRetryTimer) {
      _analyticsRetryTimer = setTimeout(() => {
        _analyticsRetryTimer = null;
        if (currentTab === 'analytics' && analyticsTab === 'inventory') drawSawtooth(sku);
      }, 60);
    }
    return;
  }
  const ctx = getEl('sawtoothChart').getContext('2d');
  if (sawtoothChartInstance) sawtoothChartInstance.destroy();

  const tokens = getThemeTokens();
  sawtoothChartTheme = getThemeMode();
  const Q   = sku.eoq || 100;
  const ROP = sku.rop || 20;
  const SS  = sku.safety_stock || 0;
  const d   = sku.daily_demand || ((ROP - SS) / (sku.lead_time_days || 7)) || 5;
  const LT  = sku.lead_time_days || 7;

  let cycle_time = Q / d;
  if (!isFinite(cycle_time) || cycle_time <= 0) cycle_time = 30;

  const points = [];
  for (let i = 0; i < 3; i++) {
    const t_start = i * cycle_time;
    const t_end   = (i + 1) * cycle_time;
    const t_order = t_end - LT;

    points.push({ x: t_start, y: Q + SS });
    if (t_order > t_start) {
      points.push({ x: t_order, y: ROP });
    }
    points.push({ x: t_end, y: Math.max(0, SS) });
    points.push({ x: t_end, y: Q + SS });
  }

  const ropPoints = [
    { x: 0, y: ROP },
    { x: 3 * cycle_time, y: ROP }
  ];

  sawtoothChartInstance = new Chart(ctx, {
    type: 'scatter',
    data: {
      datasets: [
        {
          label: 'Inventory Level (Q)',
          data: points,
          borderColor: tokens.ink,
          backgroundColor: tokens.fill,
          fill: true,
          showLine: true,
          stepped: false,
          tension: 0,
          borderWidth: 2.5,
          pointStyle: 'rect',
          pointRadius: 3
        },
        {
          label: 'Reorder Point (ROP)',
          data: ropPoints,
          borderColor: tokens.hazard,
          borderDash: [5, 5],
          showLine: true,
          pointRadius: 0,
          borderWidth: 2
        }
      ]
    },
    options: {
      responsive: true,
      maintainAspectRatio: false,
      scales: {
        x: {
          type: 'linear',
          title: { display: true, text: 'Cycle Time (Days)', color: tokens.muted, font: { family: "'Space Grotesk', sans-serif", size: 13, weight: '600' } },
          grid: { color: tokens.grid },
          ticks: { color: tokens.muted, font: { family: "'Space Grotesk', sans-serif", size: 13 } }
        },
        y: {
          title: { display: true, text: 'Stock Units', color: tokens.muted, font: { family: "'Space Grotesk', sans-serif", size: 13, weight: '600' } },
          beginAtZero: true,
          max: Q + SS + (Q * 0.12),
          grid: { color: tokens.grid },
          ticks: { color: tokens.muted, font: { family: "'Space Grotesk', sans-serif", size: 13 } }
        }
      },
      plugins: {
        legend: { display: false },
        tooltip: { enabled: true }
      }
    }
  });
}

async function ensureAnalyticsInventoryReady() {
  if (!loaded.stocks || dirty.stocks) {
    try {
      await ensureStocksLoaded(true);
    } catch (e) {
      console.error(e);
      getEl('sku-select').innerHTML = '<option value="">Failed to load items</option>';
      return;
    }
  } else if (analyticsInventoryDirty) {
    applyAnalyticsInventoryData();
  } else if (!sawtoothChartInstance || sawtoothChartTheme !== getThemeMode()) {
    renderInventoryControl();
  } else {
    sawtoothChartInstance.resize();
  }
}

function onEnterAnalyticsTab() {
  if (analyticsTab === 'overview') {
    if (!loaded.analyticsOverview || dirty.analyticsOverview) {
      loadAnalyticsOverview();
    } else if (lastSalesHistoryData && (!salesChartInstance || salesChartTheme !== getThemeMode())) {
      renderSalesChartFromData(lastSalesHistoryData);
    } else if (salesChartInstance) {
      salesChartInstance.resize();
    }
  } else {
    ensureAnalyticsInventoryReady();
  }
}

function switchAnalyticsTab(tabId) {
  analyticsTab = tabId;
  const isOverview = tabId === 'overview';
  getEl('tab-overview').classList.toggle('hidden', !isOverview);
  getEl('tab-inventory').classList.toggle('hidden', isOverview);

  const headerControls = getEl('header-controls');
  if (headerControls) headerControls.classList.toggle('hidden', !isOverview);

  const ovBtn = getEl('tab-btn-overview');
  const invBtn = getEl('tab-btn-inventory');
  ovBtn.classList.toggle('active', isOverview);
  ovBtn.setAttribute('aria-pressed', String(isOverview));
  invBtn.classList.toggle('active', !isOverview);
  invBtn.setAttribute('aria-pressed', String(!isOverview));

  if (currentTab === 'analytics') onEnterAnalyticsTab();
}

// ── VIEW 4: AUDIT HISTORY ───────────────────────────────────────
const AUDIT_PAGE_SIZE = 25;
let currentAuditFilter = 'ALL';
let currentAuditPage = 1;
let auditRows = [];

function auditActionBadge(action) {
  switch (action) {
    case 'LOGIN':   return '<span class="ib-tag-neutral">Sign in</span>';
    case 'LOGOUT':  return '<span class="ib-tag-neutral">Sign out</span>';
    case 'CREATE':  return '<span class="ib-tag-neutral">Created</span>';
    case 'UPDATE':  return '<span class="ib-tag-neutral">Updated</span>';
    case 'RESTOCK': return '<span class="ib-badge-ok">Restocked</span>';
    case 'SALE':    return '<span class="ib-tag-neutral">Sale</span>';
    case 'DELETE':  return '<span class="ib-badge-critical">Deleted</span>';
    default:        return `<span class="ib-tag-neutral">${sanitize(action)}</span>`;
  }
}

function indexDomAuditRows() {
  auditRows = [...document.querySelectorAll('#auditBody .audit-row')].map(el => {
    const action = el.dataset.action || '';
    const user = el.dataset.user || '';
    const details = el.dataset.details || '';
    return {
      el,
      action,
      haystack: `${user}\0${details}\0${action}`.toLowerCase()
    };
  });
  renderAuditPagination();
}

function renderAuditRowsFromJson(logs) {
  const tbody = getEl('auditBody');
  const list = Array.isArray(logs) ? logs : [];
  getEl('log-count').textContent = `${list.length} recorded events`;
  if (!list.length) {
    tbody.innerHTML = '<tr><td colspan="4" class="py-10 text-center ib-body-copy" style="color: var(--fg-muted);">No audit events have been recorded yet.</td></tr>';
    auditRows = [];
    renderAuditPagination();
    return;
  }
  tbody.innerHTML = list.map(log => {
    const user = sanitize(log.username || log.user_id || '');
    const action = sanitize(log.action || '');
    const details = sanitize(log.details || '');
    const ts = sanitize(log.timestamp || '');
    return `
    <tr class="audit-row" data-action="${action}" data-user="${user}" data-details="${details}">
      <td class="whitespace-nowrap ib-code" style="color: var(--fg-muted);">${ts}</td>
      <td class="whitespace-nowrap font-semibold" style="color: var(--fg-ink);">${user}</td>
      <td class="whitespace-nowrap">${auditActionBadge(log.action || '')}</td>
      <td class="ib-body-copy" style="color: var(--fg-secondary);">${details}</td>
    </tr>`;
  }).join('');
  currentAuditPage = 1;
  indexDomAuditRows();
}

async function fetchAuditLogs() {
  try {
    const res = await fetch('/api/audit');
    if (!res.ok) throw new Error('HTTP error');
    const logs = await res.json();
    renderAuditRowsFromJson(logs);
    loaded.audit = true;
    dirty.audit = false;
  } catch (e) {
    console.error('Audit fetch error', e);
    getEl('auditBody').innerHTML =
      '<tr><td colspan="4" class="py-10 text-center ib-mono" style="color: var(--accent-hazard);">Could not load audit history. <button type="button" onclick="fetchAuditLogs()" class="ib-btn-secondary ml-2">Retry</button></td></tr>';
  }
}

function renderAuditPagination() {
  const term = getEl('auditSearch').value.toLowerCase();
  const visible = [];
  for (const row of auditRows) {
    const match =
      (currentAuditFilter === 'ALL' || row.action === currentAuditFilter) &&
      (!term || row.haystack.includes(term));
    row.el.style.display = 'none';
    if (match) visible.push(row);
  }

  const total = visible.length;
  const totalPages = Math.max(1, Math.ceil(total / AUDIT_PAGE_SIZE));
  currentAuditPage = Math.min(currentAuditPage, totalPages);
  const start = (currentAuditPage - 1) * AUDIT_PAGE_SIZE;
  const end = Math.min(start + AUDIT_PAGE_SIZE, total);
  for (let i = start; i < end; i++) visible[i].el.style.display = '';

  getEl('paginationInfo').textContent =
    total === 0 ? 'No matching entries' : `Showing ${start + 1} to ${end} of ${total} entries`;
  getEl('pageIndicator').textContent = `Page ${currentAuditPage} of ${totalPages}`;
  getEl('prevBtn').disabled = currentAuditPage <= 1;
  getEl('nextBtn').disabled = currentAuditPage >= totalPages;
}

function setAuditFilter(f) {
  currentAuditFilter = f;
  currentAuditPage = 1;
  document.querySelectorAll('.filter-tab').forEach(btn => {
    const active = btn.dataset.filter === f;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-pressed', String(active));
  });
  renderAuditPagination();
}

function prevAuditPage() { if (currentAuditPage > 1) { currentAuditPage--; renderAuditPagination(); } }
function nextAuditPage() { currentAuditPage++; renderAuditPagination(); }

// ── VIEW 5: ADD OR RESTOCK ITEM ─────────────────────────────────
let addItemTab = 'new';
let html5QrcodeScannerRestock = null;

function showFormAlert(id, msg, type = 'success') {
  const el = getEl(id);
  const isOk = type === 'success';
  el.className = `mb-5 flex items-center gap-2.5 p-3.5 ib-mono ${isOk ? 'ib-alert-success' : 'ib-alert-error'}`;
  el.innerHTML = `<span class="font-semibold">${isOk ? 'Saved' : 'Error'}:</span><p class="m-0">${sanitize(msg)}</p>`;
  el.classList.remove('hidden');
  setTimeout(() => el.classList.add('hidden'), 4500);
}

function populateRestockSelect() {
  const sel = getEl('restock_sku');
  if (!sel) return;
  const prev = sel.value;
  sel.innerHTML = '<option value="">Select an item...</option>';
  allStocks.forEach(s => {
    const opt = document.createElement('option');
    opt.value = s.sku_id;
    opt.textContent = `${s.product_name} (${s.sku_id})`;
    opt.dataset.qty = s.qty_on_hand;
    sel.appendChild(opt);
  });
  if (prev && stockById.has(prev)) {
    sel.value = prev;
    sel.dispatchEvent(new Event('change'));
  }
}

async function loadRestockOptions() {
  try {
    await ensureStocksLoaded(false);
    populateRestockSelect();
  } catch (e) {
    console.error('Failed to fetch stocks', e);
    showFormAlert('restock-alert', 'Failed to load catalog items.', 'error');
  }
}

function switchAddItemTab(tab) {
  addItemTab = tab;
  const isNew = tab === 'new';
  getEl('panel-new').classList.toggle('hidden', !isNew);
  getEl('panel-restock').classList.toggle('hidden', isNew);
  getEl('tab-new').classList.toggle('active', isNew);
  getEl('tab-new').setAttribute('aria-pressed', String(isNew));
  getEl('tab-restock').classList.toggle('active', !isNew);
  getEl('tab-restock').setAttribute('aria-pressed', String(!isNew));
  if (!isNew) {
    if (!loaded.stocks || dirty.stocks) loadRestockOptions();
    else populateRestockSelect();
  }
}

async function submitNewSku() {
  const fields = ['new_name', 'new_cat', 'new_unit', 'new_order', 'new_hold', 'new_lead', 'new_qty'];
  if (fields.some(id => !getEl(id).value)) {
    showFormAlert('new-alert', 'Please complete all required item and cost fields.', 'error');
    return;
  }
  const payload = {
    product_name: getEl('new_name').value,
    category: getEl('new_cat').value,
    unit_cost: parseFloat(getEl('new_unit').value),
    order_cost: parseFloat(getEl('new_order').value),
    hold_cost_annual: parseFloat(getEl('new_hold').value),
    lead_time_days: parseInt(getEl('new_lead').value, 10),
    qty_on_hand: parseInt(getEl('new_qty').value, 10)
  };
  try {
    const data = await postJson('/api/sku/new', payload);
    if (data.status === 'ok') {
      showFormAlert('new-alert', `Item created with SKU ${data.sku_id}.`);
      fields.forEach(id => { getEl(id).value = ''; });
      markDirty(['dashboard', 'stocks', 'analyticsOverview', 'audit']);
    } else {
      showFormAlert('new-alert', data.error || 'Could not create item.', 'error');
    }
  } catch {
    showFormAlert('new-alert', 'Request failed.', 'error');
  }
}

async function submitRestock() {
  const sku_id = getEl('restock_sku').value;
  const qty_str = getEl('restock_qty').value;
  if (!sku_id) { showFormAlert('restock-alert', 'Please select an item to restock.', 'error'); return; }
  if (!qty_str) { showFormAlert('restock-alert', 'Please enter a quantity to add.', 'error'); return; }
  try {
    const data = await postJson('/api/sku/restock', {
      sku_id,
      qty_to_add: parseInt(qty_str, 10)
    });
    if (data.status === 'ok') {
      showFormAlert('restock-alert', `Restock recorded. Updated quantity on hand: ${data.new_qty}.`);
      getEl('restock_qty').value = '';
      getEl('restock_current').value = '';
      getEl('restock_sku').value = '';
      markDirty(['dashboard', 'stocks', 'analyticsOverview', 'audit']);
      await ensureStocksLoaded(true);
    } else {
      showFormAlert('restock-alert', data.error || 'Could not record restock.', 'error');
    }
  } catch {
    showFormAlert('restock-alert', 'Request failed.', 'error');
  }
}

// ── Event Binding & Hydration Boot ──────────────────────────────
let _searchTimer = null;

function bindAppEvents() {
  getEl('refreshBtn').addEventListener('click', onRefresh);

  getEl('searchInput').addEventListener('input', () => {
    clearTimeout(_searchTimer);
    _searchTimer = setTimeout(applyStocksFilters, 120);
  });
  getEl('filterStatus').addEventListener('change', applyStocksFilters);
  getEl('sortBy').addEventListener('change', applyStocksFilters);
  getEl('stocksBody').closest('.overflow-x-auto').addEventListener('scroll', closeAllKebabs, { passive: true });
  window.addEventListener('resize', closeAllKebabs);

  document.addEventListener('click', e => {
    if (!e.target.closest('[data-kebab]')) closeAllKebabs();
  });

  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      closeAllKebabs();
      const editModal = getEl('editModal');
      if (editModal && !editModal.classList.contains('hidden')) closeEditModal();
    }
  });

  getEl('scanBtn').addEventListener('click', async () => {
    const container = getEl('scanner-container');
    container.classList.remove('hidden');
    try {
      await loadHtml5Qrcode();
    } catch (err) {
      container.classList.add('hidden');
      console.error(err);
      return;
    }
    if (!html5QrcodeScanner) {
      html5QrcodeScanner = new Html5QrcodeScanner('reader', { fps: 10, qrbox: { width: 250, height: 250 } }, false);
      html5QrcodeScanner.render(
        decodedText => {
          const input = getEl('searchInput');
          input.value = decodedText;
          applyStocksFilters();
          getEl('closeScanBtn').click();
        },
        () => {}
      );
    }
  });

  getEl('closeScanBtn').addEventListener('click', () => {
    getEl('scanner-container').classList.add('hidden');
    if (html5QrcodeScanner) { html5QrcodeScanner.clear(); html5QrcodeScanner = null; }
  });

  getEl('auditSearch').addEventListener('input', () => {
    currentAuditPage = 1;
    renderAuditPagination();
  });

  getEl('restock_sku').addEventListener('change', e => {
    const opt = e.target.selectedOptions[0];
    getEl('restock_current').value = opt && opt.value ? opt.dataset.qty : '';
  });

  getEl('scanBtnRestock').addEventListener('click', async () => {
    const container = getEl('scanner-container-restock');
    container.classList.remove('hidden');
    try {
      await loadHtml5Qrcode();
    } catch (err) {
      container.classList.add('hidden');
      console.error(err);
      return;
    }
    if (!html5QrcodeScannerRestock) {
      html5QrcodeScannerRestock = new Html5QrcodeScanner(
        'reader-restock',
        { fps: 10, qrbox: { width: 250, height: 250 } },
        false
      );
      html5QrcodeScannerRestock.render(decodedText => {
        const sel = getEl('restock_sku');
        for (let i = 0; i < sel.options.length; i++) {
          if (sel.options[i].value === decodedText) {
            sel.selectedIndex = i;
            sel.dispatchEvent(new Event('change'));
            break;
          }
        }
        getEl('closeScanBtnRestock').click();
      }, () => {});
    }
  });

  getEl('closeScanBtnRestock').addEventListener('click', () => {
    getEl('scanner-container-restock').classList.add('hidden');
    if (html5QrcodeScannerRestock) {
      html5QrcodeScannerRestock.clear();
      html5QrcodeScannerRestock = null;
    }
  });

  window.addEventListener('fullstock:theme-changed', () => {
    if (currentTab === 'analytics') {
      if (!getEl('tab-overview').classList.contains('hidden') && lastSalesHistoryData) {
        renderSalesChartFromData(lastSalesHistoryData);
      }
      if (!getEl('tab-inventory').classList.contains('hidden') && allStocks.length > 0) {
        renderInventoryControl();
      }
    }
  });

  window.addEventListener('hashchange', syncRouteFromHash);
}

document.addEventListener('DOMContentLoaded', () => {
  const initialTab = document.body.dataset.initialTab || 'dashboard';
  const hashTab = window.location.hash ? window.location.hash.slice(1) : '';
  const startTab = VALID_TABS.has(hashTab) ? hashTab : (VALID_TABS.has(initialTab) ? initialTab : 'dashboard');

  if (window.location.pathname !== '/dashboard' || !VALID_TABS.has(hashTab)) {
    history.replaceState(null, '', '/dashboard#' + startTab);
  }

  bindAppEvents();

  const init = window.__FULLSTOCK_INIT__;
  if (init && typeof init === 'object') {
    delete window.__FULLSTOCK_INIT__;
    if (init.summary && init.alerts) {
      renderDashboardCards(init.summary);
      renderDashboardTable(init.alerts);
      renderLowStockPanel(init.alerts);
      loaded.dashboard = true;
    }
    if (Array.isArray(init.stocks)) {
      setSharedStocks(init.stocks);
    }
  }

  if (initialTab === 'audit') {
    indexDomAuditRows();
    loaded.audit = true;
  }

  activateTab(startTab);

  setInterval(() => {
    if (!document.hidden && currentTab === 'dashboard') onRefresh();
  }, 5 * 60 * 1000);
});
