/* static/files.js : explorateur de fichiers. Les noms viennent du disque : toujours textContent, jamais innerHTML. */
(() => {
    const $ = (id) => document.getElementById(id);
    const section = $('files');

    const state = {
        path: '/',
        entries: [],
        writable: false,
        selected: new Set(), // chemins, ou identifiants dans la corbeille
        order: 'name',
        ascending: true,
        hidden: false,
        trash: false,
        query: '',
        clipboard: null, // { paths, cut }
        preview: null,
    };
    let request = 0; // seule la dernière navigation compte
    let typing; // délai avant de lancer la recherche
    let searching = null; // AbortController de la recherche en cours

    /* ---------- Échanges avec le serveur ---------- */

    async function call(url, body) {
        const response = await fetch(`/files/${url}`, body === undefined ? {} : {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body),
        });
        if (!response.ok) throw new Error(await response.text() || `Erreur ${response.status}`);
        return response.headers.get('Content-Type')?.includes('json') ? response.json() : null;
    }

    const query = (values) => new URLSearchParams(values).toString();

    function showError(error) {
        $('ex-message').textContent = error ? error.message : '';
        $('ex-message').hidden = !error;
    }

    /** Lance une action, affiche son erreur éventuelle, puis recharge la liste. */
    async function act(action) {
        try {
            await action();
            await load();
        } catch (error) {
            await load().catch(() => {});
            showError(error);
        }
    }

    /* ---------- Affichage ---------- */

    function element(tag, properties = {}, ...children) {
        const node = Object.assign(document.createElement(tag), properties);
        node.append(...children);
        return node;
    }

    function icon(directory) {
        const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
        svg.setAttribute('viewBox', '0 0 18 18');
        svg.setAttribute('aria-hidden', 'true');
        if (directory) svg.setAttribute('class', 'folder');
        const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
        path.setAttribute('d', directory
            ? 'M1 4a2 2 0 0 1 2-2h4l2 2h6a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2z'
            : 'M4 1h6l5 5v9a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V3a2 2 0 0 1 2-2zm5 1.500V7h4.500z');
        svg.append(path);
        return svg;
    }

    function size(bytes) {
        const units = ['o', 'Ko', 'Mo', 'Go', 'To'];
        let unit = 0;
        while (bytes >= 1000 && unit < units.length - 1) {
            bytes /= 1000;
            unit += 1;
        }
        return `${bytes.toLocaleString('fr-FR', { maximumFractionDigits: bytes < 100 && unit ? 1 : 0 })} ${units[unit]}`;
    }

    const date = (ms) => new Date(ms).toLocaleString('fr-FR', { dateStyle: 'medium', timeStyle: 'short' });
    const plural = (n, word) => `${n} ${word}${n > 1 ? 's' : ''}`;
    const parentOf = (path) => path.slice(0, path.lastIndexOf('/')) || '/';

    function visible() {
        const direction = state.ascending ? 1 : -1;
        return state.entries
            .filter((entry) => state.hidden || state.trash || !entry.name.startsWith('.'))
            .sort((a, b) => (b.dir - a.dir) || direction * (state.order === 'name'
                ? a.name.localeCompare(b.name, 'fr', { numeric: true })
                : a[state.order] - b[state.order]));
    }

    const picked = () => state.entries.filter((entry) => state.selected.has(entry.path));

    function renderCrumbs() {
        const parts = state.path.split('/').filter(Boolean);
        const crumbs = [['Stockage', '/'], ...parts.map((part, i) => [part, `/${parts.slice(0, i + 1).join('/')}`])];
        $('ex-crumbs').replaceChildren(...(state.trash ? [['Corbeille', '']] : crumbs).map(([label, path]) => {
            const button = element('button', { type: 'button', textContent: label, onclick: () => !state.trash && open(path) });
            if (!state.trash) acceptDrop(button, path);
            return button;
        }));
    }

    function renderRows() {
        const cut = new Set(state.clipboard?.cut ? state.clipboard.paths : []);
        const entries = visible();
        $('ex-rows').replaceChildren(...entries.map((entry) => {
            const box = element('input', { type: 'checkbox', checked: state.selected.has(entry.path), ariaLabel: `Sélectionner ${entry.name}` });
            const name = element('button', { type: 'button', className: 'ex-open', title: entry.name }, icon(entry.dir), element('span', { textContent: entry.name }));
            // Hors du dossier affiché, on précise d'où vient l'élément.
            const place = state.trash ? parentOf(entry.origin) : state.query && parentOf(entry.path);
            if (place) name.append(element('span', { className: 'muted', textContent: place }));
            if (entry.link) name.append(element('span', { className: 'muted', textContent: 'lien' }));
            if (entry.protected && !state.trash) name.append(element('span', { className: 'muted', textContent: entry.readonly ? 'lecture seule' : 'volume' }));

            const row = element('tr', {},
                element('td', {}, box),
                element('td', {}, name),
                element('td', { textContent: entry.dir ? '–' : size(entry.size) }),
                element('td', { textContent: date(entry.modified) }));
            row.classList.toggle('selected', box.checked);
            row.classList.toggle('cut', cut.has(entry.path));
            row.addEventListener('click', (evt) => {
                if (evt.target.closest('.ex-open') && !state.trash && !evt.ctrlKey && !evt.metaKey) {
                    openEntry(entry);
                } else {
                    toggle(entry.path);
                }
            });
            if (!state.trash) {
                row.draggable = true;
                row.addEventListener('dragstart', (evt) => {
                    if (!state.selected.has(entry.path)) {
                        state.selected = new Set([entry.path]);
                        row.classList.add('selected');
                    }
                    evt.dataTransfer.setData('application/x-elements', JSON.stringify([...state.selected]));
                    evt.dataTransfer.effectAllowed = 'move';
                });
                if (entry.dir && !entry.readonly) acceptDrop(row, entry.path);
                // Sans cela, le dépôt remonterait au dossier affiché.
                else if (entry.dir) row.addEventListener('dragover', (evt) => evt.stopPropagation());
            }
            return row;
        }));

        $('ex-empty').hidden = entries.length > 0;
        $('ex-empty').textContent = state.trash ? 'La corbeille est vide.'
            : searching ? 'Recherche en cours…'
            : state.query ? 'Aucun résultat.'
            : state.writable ? 'Dossier vide. Glissez des fichiers ici pour les envoyer.' : 'Dossier vide.';
        section.querySelectorAll('[data-order]').forEach((button) => {
            const cell = button.parentElement;
            if (button.dataset.order === state.order) cell.setAttribute('aria-sort', state.ascending ? 'ascending' : 'descending');
            else cell.removeAttribute('aria-sort');
        });
        renderActions(entries);
    }

    function renderActions(entries) {
        const selection = picked();
        const canWrite = state.writable && !state.query;
        $('ex-actions').hidden = state.trash;
        section.querySelector('[data-order=modified]').textContent = state.trash ? 'Supprimé' : 'Modifié';
        $('ex-trash-actions').hidden = !state.trash;
        $('ex-search').hidden = state.trash;
        $('ex-selection').hidden = state.trash || !selection.length;
        $('ex-count').textContent = `${plural(selection.length, 'élément')} sélectionné${selection.length > 1 ? 's' : ''}`;
        section.querySelectorAll('[data-write]').forEach((b) => { b.disabled = !canWrite; });
        section.querySelectorAll('[data-move]').forEach((b) => { b.disabled = selection.some((e) => e.protected); });
        section.querySelectorAll('[data-single]').forEach((b) => { b.hidden = selection.length !== 1; });
        section.querySelectorAll('[data-picked]').forEach((b) => { b.disabled = !selection.length; });
        section.querySelector('[data-do=emptyTrash]').disabled = !entries.length;
        section.querySelector('[data-do=toggleHidden]').ariaPressed = String(state.hidden);

        const paste = section.querySelector('[data-do=paste]');
        paste.hidden = !state.clipboard;
        if (state.clipboard) paste.textContent = `Coller ${plural(state.clipboard.paths.length, 'élément')}`;

        $('ex-all').checked = entries.length > 0 && entries.every((e) => state.selected.has(e.path));
        $('ex-all').indeterminate = selection.length > 0 && !$('ex-all').checked;
    }

    function render() {
        renderCrumbs();
        renderRows();
    }

    function toggle(path) {
        if (!state.selected.delete(path)) state.selected.add(path);
        renderRows();
    }

    /* ---------- Navigation ---------- */

    /** Affiche les résultats à mesure que le serveur les trouve. */
    async function search(id) {
        const controller = new AbortController();
        const found = [];
        const show = () => {
            state.entries = [...found];
            $('ex-status').textContent = `Recherche en cours… ${plural(found.length, 'résultat')}`;
            renderRows();
        };
        searching = controller;
        showError(null);
        renderCrumbs();
        show();
        // Regroupe les arrivées : redessiner à chaque résultat serait trop lourd.
        let shown = 0;
        const timer = setInterval(() => {
            if (found.length === shown || id !== request) return;
            shown = found.length;
            show();
        }, 250);
        try {
            const response = await fetch(`/files/search?${query({ path: state.path, q: state.query, hidden: state.hidden })}`, { signal: controller.signal });
            if (!response.ok) throw new Error(await response.text() || `Erreur ${response.status}`);
            const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
            let rest = '';
            for (;;) {
                const { done, value } = await reader.read();
                if (done) return found;
                const lines = (rest + value).split('\n');
                rest = lines.pop();
                found.push(...lines.map((line) => JSON.parse(line)));
            }
        } catch (error) {
            if (id === request) throw error;
            return found; // remplacée par une autre navigation
        } finally {
            clearInterval(timer);
            if (searching === controller) searching = null;
        }
    }

    async function load() {
        const id = ++request;
        searching?.abort();
        searching = null;
        let entries;
        let status;
        if (state.trash) {
            entries = (await call('trash')).map((item) => ({ ...item, path: item.id, modified: item.deleted }));
            status = 'Les éléments restent ici, et occupent de la place, jusqu’à leur suppression définitive.';
        } else if (state.query) {
            entries = await search(id);
            status = entries.length >= 300 ? 'Les 300 premiers résultats. Précisez la recherche' : plural(entries.length, 'résultat');
            if (state.path === '/') status += '. Les dossiers en lecture seule ne sont pas inclus : ouvrez-les pour y chercher.';
        } else {
            const listing = await call(`list?${query({ path: state.path })}`);
            if (id !== request) return;
            ({ entries } = listing);
            state.path = listing.path;
            state.writable = listing.writable;
            status = plural(entries.length, 'élément');
            if (listing.total) status += `, ${size(listing.free)} libres sur ${size(listing.total)}`;
            if (!listing.writable) status += '. Dossier protégé, en lecture seule.';
        }
        if (id !== request) return;
        state.entries = entries;
        const known = new Set(entries.map((e) => e.path));
        state.selected = new Set([...state.selected].filter((path) => known.has(path)));
        $('ex-status').textContent = status;
        showError(null);
        render();
    }

    async function open(path, { remember = true } = {}) {
        const previous = state.path;
        clearTimeout(typing);
        Object.assign(state, { path, query: '', trash: false });
        state.selected.clear();
        $('ex-search').value = '';
        try {
            await load();
            if (remember) history.pushState(null, '', `${location.pathname}${location.search}#${encodeURI(state.path)}`);
        } catch (error) {
            state.path = previous;
            showError(error);
        }
    }

    const hashPath = () => {
        try {
            return decodeURI(location.hash.slice(1)) || '/';
        } catch {
            return '/';
        }
    };

    window.addEventListener('popstate', () => {
        if (!section.hidden) open(hashPath(), { remember: false });
    });

    document.addEventListener('tabchange', (evt) => {
        if (evt.detail !== 'fichiers') return;
        history.replaceState(null, '', `${location.pathname}${location.search}#${encodeURI(state.path)}`);
        load().catch(showError);
    });

    function openEntry(entry) {
        if (entry.dir) open(entry.path);
        else preview(entry);
    }

    /* ---------- Actions ---------- */

    /** Demande un nom ; `null` si annulé. */
    function askName(title, value = '') {
        const dialog = $('ex-name');
        const input = dialog.querySelector('input');
        dialog.querySelector('h2').textContent = title;
        input.value = value;
        dialog.returnValue = '';
        dialog.showModal();
        // Présélectionne le nom sans l'extension.
        const dot = value.lastIndexOf('.');
        input.setSelectionRange(0, dot > 0 ? dot : value.length);
        return new Promise((resolve) => {
            dialog.addEventListener('close', () => {
                resolve(dialog.returnValue === 'ok' ? input.value.trim() : null);
            }, { once: true });
        });
    }

    async function create(title, dir) {
        const name = await askName(title);
        if (name) await act(() => call('create', { path: state.path, name, dir }));
    }

    function save(url, name = '') {
        element('a', { href: url, download: name }).click();
    }

    function toClipboard(cut) {
        state.clipboard = { paths: picked().map((e) => e.path), cut };
        state.selected.clear();
        renderRows();
    }

    async function transfer(paths, destination, cut) {
        await act(async () => {
            await call('transfer', { paths, destination, cut });
            watchJobs();
        });
    }

    const actions = {
        newFolder: () => create('Nouveau dossier', true),
        newFile: () => create('Nouveau fichier', false),
        pickFiles: () => $('ex-files').click(),
        pickFolder: () => $('ex-folder').click(),
        copy: () => toClipboard(false),
        cut: () => toClipboard(true),
        async paste() {
            const { paths, cut } = state.clipboard;
            if (cut) state.clipboard = null;
            await transfer(paths, state.path, cut);
        },
        toggleHidden() {
            state.hidden = !state.hidden;
            if (state.query) load().catch(showError);
            else renderRows();
        },
        unselect() {
            state.selected.clear();
            renderRows();
        },
        download() {
            const selection = picked();
            if (selection.length === 1 && !selection[0].dir) {
                save(`/files/raw?${query({ path: selection[0].path, download: true })}`, selection[0].name);
                return;
            }
            // Une archive par dossier parent : une recherche peut mélanger plusieurs emplacements.
            const groups = Map.groupBy(selection, (entry) => parentOf(entry.path));
            groups.forEach((entries, path) => {
                save(`/files/zip?${new URLSearchParams([['path', path], ...entries.map((e) => ['name', e.name])])}`);
            });
        },
        async rename() {
            const [entry] = picked();
            const name = await askName('Renommer', entry.name);
            if (!name || name === entry.name) return;
            await act(async () => {
                await call('rename', { path: entry.path, name });
                // Garde l'élément sélectionné sous son nouveau nom.
                state.selected = new Set([`${parentOf(entry.path).replace(/\/$/, '')}/${name}`]);
            });
        },
        async usage() {
            const [entry] = picked();
            try {
                $('ex-status').textContent = 'Calcul de la taille…';
                const usage = await call(`usage?${query({ path: entry.path })}`);
                $('ex-status').textContent = `${entry.name} : ${size(usage.size)}`
                    + (entry.dir ? `, ${plural(usage.files, 'fichier')}, ${plural(usage.folders - 1, 'sous-dossier')}` : '');
            } catch (error) {
                showError(error);
            }
        },
        remove: () => act(() => call('trash', { items: picked().map((e) => e.path) })),
        openTrash() {
            state.trash = true;
            state.query = '';
            $('ex-search').value = '';
            state.selected.clear();
            load().catch(showError);
        },
        closeTrash: () => open(state.path, { remember: false }),
        restore: () => act(() => call('trash/restore', { items: [...state.selected] })),
        purge() {
            const count = state.selected.size;
            if (confirm(`Supprimer définitivement ${plural(count, 'élément')} ? Impossible de revenir en arrière.`)) {
                act(() => call('trash/purge', { items: [...state.selected] }));
            }
        },
        emptyTrash() {
            if (confirm('Vider la corbeille ? Impossible de revenir en arrière.')) {
                act(() => call('trash/purge', { items: state.entries.map((e) => e.path) }));
            }
        },
        closeName: () => $('ex-name').close(''),
        closePreview: () => closePreview(),
        previous: () => step(-1),
        next: () => step(1),
        save: () => saveText(),
    };

    section.addEventListener('click', (evt) => {
        const button = evt.target.closest('[data-do]');
        const order = evt.target.closest('[data-order]')?.dataset.order;
        if (button) {
            actions[button.dataset.do]();
        } else if (order) {
            state.ascending = state.order === order ? !state.ascending : order === 'name';
            state.order = order;
            renderRows();
        }
    });

    $('ex-all').addEventListener('change', (evt) => {
        state.selected = new Set(evt.target.checked ? visible().map((e) => e.path) : []);
        renderRows();
    });

    function startSearch() {
        clearTimeout(typing);
        state.query = $('ex-search').value.trim();
        load().catch(showError);
    }
    $('ex-search').addEventListener('input', () => {
        clearTimeout(typing);
        typing = setTimeout(startSearch, 300);
    });
    $('ex-search').addEventListener('keydown', (evt) => {
        if (evt.key === 'Enter') startSearch();
    });

    document.addEventListener('keydown', (evt) => {
        if (section.hidden || document.querySelector('dialog[open]') || evt.target.matches('input:not([type=checkbox]), textarea, select')) {
            if ($('ex-preview').open && !evt.target.matches('textarea, video, audio')) {
                if (evt.key === 'ArrowLeft') step(-1);
                if (evt.key === 'ArrowRight') step(1);
            }
            return;
        }
        const control = evt.ctrlKey || evt.metaKey;
        const selection = picked();
        const movable = selection.length > 0 && !selection.some((e) => e.protected);
        const run = (action) => {
            evt.preventDefault();
            action();
        };
        if (control && evt.key === 'a') {
            run(() => {
                state.selected = new Set(visible().map((e) => e.path));
                renderRows();
            });
        } else if (evt.key === 'Escape' && selection.length) run(actions.unselect);
        else if (state.trash) return;
        else if (control && evt.key === 'c' && selection.length && !getSelection().toString()) run(actions.copy);
        else if (control && evt.key === 'x' && movable) run(actions.cut);
        else if (control && evt.key === 'v' && state.clipboard && state.writable && !state.query) run(actions.paste);
        else if (evt.key === 'Delete' && movable) run(actions.remove);
        else if (evt.key === 'F2' && movable && selection.length === 1) run(actions.rename);
        else if (evt.key === 'Backspace' && state.path !== '/') run(() => open(parentOf(state.path)));
    });

    /* ---------- Copies et déplacements en cours ---------- */

    function progress(label, onCancel) {
        const text = element('span', { textContent: label, title: label });
        const value = element('span', { className: 'muted' });
        const cancel = element('button', { type: 'button', className: 'button small', textContent: 'Annuler', onclick: onCancel });
        const fill = element('span');
        fill.style.width = '0';
        const row = element('div', { className: 'transfer' }, text, value, cancel, element('div', { className: 'bar' }, fill));
        $('ex-transfers').append(row);
        return {
            update(done, total) {
                const percent = total ? Math.floor((done / total) * 100) : 0;
                fill.style.width = `${percent}%`;
                value.textContent = total ? `${size(done)} sur ${size(total)} (${percent} %)` : 'En cours…';
            },
            fail(message) {
                value.textContent = message;
                value.className = 'error';
                cancel.textContent = 'Fermer';
                cancel.onclick = () => row.remove();
            },
            remove: () => row.remove(),
        };
    }

    const shownJobs = new Map();
    let settled = null; // tâches déjà terminées à l'ouverture de la page : rien à afficher
    let watching = false;

    async function watchJobs() {
        if (watching) return;
        watching = true;
        try {
            let running;
            do {
                const jobs = await call('jobs');
                settled ??= new Set(jobs.filter((job) => !job.running).map((job) => job.id));
                running = jobs.some((job) => job.running);
                let finished = false;
                for (const job of jobs.filter((j) => !settled.has(j.id))) {
                    if (job.running || job.error) {
                        if (!shownJobs.has(job.id)) {
                            shownJobs.set(job.id, progress(job.label, () => call(`jobs/${job.id}/cancel`, {})));
                        }
                        shownJobs.get(job.id).update(job.done, job.total);
                    }
                    if (!job.running) {
                        settled.add(job.id);
                        finished = true;
                        if (job.error) shownJobs.get(job.id).fail(job.error);
                        else shownJobs.get(job.id)?.remove();
                    }
                }
                if (finished) await load();
                if (running) await new Promise((resolve) => setTimeout(resolve, 500));
            } while (running);
        } catch (error) {
            showError(error);
        } finally {
            watching = false;
        }
    }

    /* ---------- Envoi ---------- */

    function send(file, name, path) {
        return new Promise((resolve) => {
            const xhr = new XMLHttpRequest();
            const row = progress(`Envoi de ${name}`, () => xhr.abort());
            xhr.upload.onprogress = (evt) => row.update(evt.loaded, evt.total);
            xhr.onload = () => {
                if (xhr.status === 200) row.remove();
                else row.fail(xhr.responseText || `Erreur ${xhr.status}`);
                resolve();
            };
            xhr.onerror = () => { row.fail('Envoi interrompu'); resolve(); };
            xhr.onabort = () => { row.remove(); resolve(); };
            xhr.open('POST', `/files/upload?${query({ path, name })}`);
            xhr.setRequestHeader('Content-Type', 'application/octet-stream');
            xhr.send(file);
        });
    }

    let sending = 0;

    /** `files` : liste de [fichier, nom relatif]. Trois envois à la fois. */
    async function upload(files, path) {
        const queue = [...files];
        sending += 1;
        await Promise.all(Array.from({ length: 3 }, async () => {
            while (queue.length) {
                const [file, name] = queue.shift();
                await send(file, name, path);
            }
        }));
        sending -= 1;
        load().catch(showError);
    }

    window.addEventListener('beforeunload', (evt) => {
        if (sending || isEdited()) evt.preventDefault();
    });

    for (const input of [$('ex-files'), $('ex-folder')]) {
        input.addEventListener('change', () => {
            upload([...input.files].map((file) => [file, file.webkitRelativePath || file.name]), state.path);
            input.value = '';
        });
    }

    /** Parcourt un dossier déposé depuis l'ordinateur. */
    async function readDropped(item, prefix = '') {
        if (item.isFile) {
            const file = await new Promise((resolve, reject) => { item.file(resolve, reject); });
            return [[file, prefix + item.name]];
        }
        const reader = item.createReader();
        const files = [];
        for (;;) {
            // Le navigateur livre le contenu par lots, jusqu'à un lot vide.
            const batch = await new Promise((resolve, reject) => { reader.readEntries(resolve, reject); });
            if (!batch.length) return files;
            for (const child of batch) files.push(...await readDropped(child, `${prefix}${item.name}/`));
        }
    }

    function acceptDrop(target, path) {
        target.addEventListener('dragover', (evt) => {
            const internal = evt.dataTransfer.types.includes('application/x-elements');
            const destination = path ?? state.path;
            const allowed = internal ? path !== undefined && !state.selected.has(path)
                : evt.dataTransfer.types.includes('Files') && !state.trash && (path !== undefined || (state.writable && !state.query));
            if (!allowed || !destination) return;
            evt.preventDefault();
            evt.stopPropagation();
            target.classList.add('over');
        });
        target.addEventListener('dragleave', () => target.classList.remove('over'));
        target.addEventListener('drop', async (evt) => {
            evt.preventDefault();
            evt.stopPropagation();
            target.classList.remove('over');
            const destination = path ?? state.path;
            const internal = evt.dataTransfer.getData('application/x-elements');
            if (internal) {
                if (path !== undefined) transfer(JSON.parse(internal), destination, true);
                return;
            }
            // À lire avant tout `await` : la liste est vidée ensuite.
            const items = [...evt.dataTransfer.items].map((item) => item.webkitGetAsEntry()).filter(Boolean);
            try {
                upload((await Promise.all(items.map((item) => readDropped(item)))).flat(), destination);
            } catch {
                showError(new Error('Impossible de lire les fichiers déposés'));
            }
        });
    }
    acceptDrop($('ex-drop'));

    /* ---------- Aperçu et édition ---------- */

    const KINDS = {
        image: /\.(jpe?g|png|gif|webp|avif|svg|bmp|ico)$/i,
        video: /\.(mp4|webm|mov|m4v|ogv|mkv)$/i,
        audio: /\.(mp3|flac|wav|ogg|m4a|aac|opus)$/i,
        iframe: /\.pdf$/i,
    };

    function isEdited() {
        const area = $('ex-content').querySelector('textarea');
        return Boolean(area) && area.value !== area.defaultValue;
    }

    const leaveText = () => !isEdited() || confirm('Fermer sans enregistrer les modifications ?');

    async function preview(entry) {
        const dialog = $('ex-preview');
        const content = $('ex-content');
        const url = `/files/raw?${query({ path: entry.path })}`;
        const error = dialog.querySelector('.error');
        state.preview = { entry };
        error.textContent = '';
        dialog.querySelector('h2').textContent = entry.name;
        dialog.querySelector('a').href = `${url}&download=true`;
        dialog.querySelector('[data-do=save]').hidden = true;
        content.replaceChildren();
        if (!dialog.open) dialog.showModal();

        const kind = Object.keys(KINDS).find((k) => KINDS[k].test(entry.name));
        if (kind) {
            const media = element(kind === 'image' ? 'img' : kind, { src: url });
            if (kind === 'image') media.alt = entry.name;
            if (kind === 'iframe') media.title = entry.name;
            if (kind === 'video' || kind === 'audio') media.controls = true;
            media.onerror = () => { error.textContent = 'Ce format ne peut pas être lu par le navigateur. Téléchargez le fichier.'; };
            content.append(media);
            return;
        }
        try {
            const text = await call(`text?${query({ path: entry.path })}`);
            if (state.preview?.entry !== entry) return;
            state.preview.modified = text.modified;
            // Une zone de texte convertit les fins de ligne Windows : on les rétablit à l'enregistrement.
            state.preview.windows = text.content.includes('\r\n');
            // defaultValue sert de référence pour savoir si le texte a changé.
            content.append(element('textarea', { defaultValue: text.content.replaceAll('\r\n', '\n'), readOnly: !text.writable, spellcheck: false, ariaLabel: entry.name }));
            dialog.querySelector('[data-do=save]').hidden = !text.writable;
        } catch (failure) {
            if (state.preview?.entry === entry) content.append(element('p', { className: 'muted', textContent: failure.message }));
        }
    }

    async function saveText() {
        const area = $('ex-content').querySelector('textarea');
        const { entry, modified, windows } = state.preview;
        const error = $('ex-preview').querySelector('.error');
        const content = area.value;
        try {
            state.preview.modified = await call('text', {
                path: entry.path, modified, content: windows ? content.replaceAll('\n', '\r\n') : content,
            });
            area.defaultValue = content;
            error.textContent = '';
            load().catch(showError);
        } catch (failure) {
            error.textContent = failure.message;
        }
    }

    function step(offset) {
        const files = visible().filter((entry) => !entry.dir);
        const index = files.findIndex((entry) => entry.path === state.preview.entry.path);
        const next = files[index + offset];
        if (next && leaveText()) preview(next);
    }

    function closePreview() {
        if (!leaveText()) return;
        $('ex-preview').close();
    }

    $('ex-preview').addEventListener('cancel', (evt) => {
        if (!leaveText()) evt.preventDefault();
    });
    $('ex-preview').addEventListener('close', () => {
        $('ex-content').replaceChildren(); // arrête la lecture en cours
        state.preview = null;
    });

    /* ---------- Démarrage ---------- */

    if (!section.hidden) {
        open(hashPath(), { remember: false });
        watchJobs();
    }
})();
