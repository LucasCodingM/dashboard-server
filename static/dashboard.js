/* static/dashboard.js */

const dashboard = () => document.getElementById('dashboard');

// Lus par hx-vals à chaque rafraîchissement.
let currentTab = dashboard().dataset.tab;
let currentRange = dashboard().dataset.range;

/* ---------- Rafraîchissement ---------- */

/** Écrit les heures des axes dans le fuseau du navigateur. */
function formatTimes() {
    const long = ['7j', '30j'].includes(dashboard().dataset.range);
    const format = new Intl.DateTimeFormat('fr-FR', long
        ? { day: '2-digit', month: '2-digit' }
        : { hour: '2-digit', minute: '2-digit' });
    dashboard().querySelectorAll('[data-ts]').forEach((label) => {
        label.textContent = format.format(new Date(label.dataset.ts * 1000));
    });
}

function refresh() {
    document.querySelectorAll('nav [data-tab]').forEach((tab) => {
        tab.classList.toggle('active', tab.dataset.tab === currentTab);
    });
    document.querySelectorAll('.ranges [data-range]').forEach((button) => {
        button.classList.toggle('active', button.dataset.range === currentRange);
    });
    document.querySelector('.ranges').hidden = !['ensemble', 'reseau'].includes(currentTab);
    document.getElementById('downloads').hidden = currentTab !== 'telechargements';
    document.getElementById('files').hidden = currentTab !== 'fichiers';
    history.replaceState(null, '', `/?tab=${currentTab}&range=${currentRange}`);
    document.dispatchEvent(new CustomEvent('tabchange', { detail: currentTab }));
    htmx.trigger('#poller', 'refresh');
}

document.addEventListener('click', (evt) => {
    const tab = evt.target.closest('a[data-tab]');
    const range = evt.target.closest('button[data-range]');
    const header = evt.target.closest('[data-sort] th');
    if (tab && !evt.metaKey && !evt.ctrlKey) {
        evt.preventDefault();
        currentTab = tab.dataset.tab;
        refresh();
    } else if (range) {
        currentRange = range.dataset.range;
        refresh();
    } else if (header) {
        toggleSort(header);
    }
});

/* ---------- Tri des tableaux ---------- */

const sorts = {}; // tableau → { column, ascending }

function toggleSort(header) {
    const name = header.closest('table').dataset.sort;
    const column = header.cellIndex;
    const previous = sorts[name];
    // Premier clic : ordre alphabétique pour les textes, plus grand d'abord pour les nombres.
    const numeric = header.closest('table').querySelector(`td:nth-child(${column + 1})[data-value]`);
    sorts[name] = { column, ascending: previous?.column === column ? !previous.ascending : !numeric };
    applySort();
}

function applySort() {
    const table = dashboard().querySelector('[data-sort]');
    const sort = table && sorts[table.dataset.sort];
    if (!sort) return;
    const header = table.tHead.rows[0].cells;
    [...header].forEach((cell) => cell.removeAttribute('aria-sort'));
    header[sort.column].setAttribute('aria-sort', sort.ascending ? 'ascending' : 'descending');

    const body = table.tBodies[0];
    const rows = [...body.rows].sort((a, b) => {
        const [x, y] = [a.cells[sort.column], b.cells[sort.column]];
        const order = x.dataset.value !== undefined
            ? x.dataset.value - y.dataset.value
            : x.textContent.localeCompare(y.textContent, 'fr', { numeric: true });
        return sort.ascending ? order : -order;
    });
    body.append(...rows);
}

// Avant l'affichage de chaque nouvelle version, donc sans clignotement.
document.body.addEventListener('htmx:afterSwap', (evt) => {
    if (evt.detail.target.id === 'dashboard') {
        formatTimes();
        applySort();
    }
});

formatTimes();

/* ---------- Téléchargements ---------- */

function addUrlRow() {
    const row = document.querySelector('#url-list .url-row').cloneNode(true);
    row.querySelector('button')?.remove();
    const input = row.querySelector('input');
    input.value = '';
    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'button small';
    remove.textContent = 'Retirer';
    remove.addEventListener('click', () => row.remove());
    row.append(remove);
    document.getElementById('url-list').append(row);
    input.focus();
}

function toggleCustomPath(select) {
    const custom = select.value === 'custom';
    document.getElementById('custom-path-row').hidden = !custom;
    document.getElementById('custom-path-input').required = custom;
}

/** Appelé par le fragment HTML que renvoie /download. */
function initTaskSSE(taskId) {
    const log = document.getElementById(`task-log-${taskId}`);
    if (!log) return;
    const source = new EventSource(`/download/logs/${taskId}/stream`);

    source.addEventListener('log', (evt) => {
        const atBottom = log.scrollHeight - log.scrollTop <= log.clientHeight + 40;
        log.insertAdjacentText('beforeend', `${evt.data}\n`);
        if (atBottom) log.scrollTop = log.scrollHeight;
    });
    source.addEventListener('done', () => {
        const badge = document.getElementById(`task-badge-${taskId}`);
        badge.textContent = 'Terminé';
        badge.classList.add('done');
        document.getElementById(`task-stop-${taskId}`).remove();
        source.close();
    });
    source.onerror = () => source.close();
}

function clearDoneTasks() {
    document.querySelectorAll('.task-badge.done').forEach((badge) => badge.closest('.task-card').remove());
    fetch('/download/clear', { method: 'POST' });
}

/* ---------- Choix du dossier ---------- */

document.addEventListener('htmx:afterSettle', (evt) => {
    const marker = evt.detail.target.id === 'browser-content'
        && evt.detail.target.querySelector('[data-current-path]');
    if (marker) document.getElementById('fb-current-path').textContent = marker.dataset.currentPath;
});

function openFileBrowser() {
    document.getElementById('file-browser').showModal();
    const path = document.getElementById('custom-path-input').value.trim();
    htmx.ajax('GET', `/browse${path ? `?path=${encodeURIComponent(path)}` : ''}`, '#browser-content');
}

function closeFileBrowser() {
    document.getElementById('file-browser').close();
}

function selectBrowserPath() {
    document.getElementById('custom-path-input').value = document.getElementById('fb-current-path').textContent.trim();
    closeFileBrowser();
}
