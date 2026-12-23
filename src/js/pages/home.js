// The Play page: a lobby over the landscape (instance, version, Play), then, as you scroll down while the
// world blurs away behind it, your instances, the selected instance's settings and the launcher's settings.
// The friends list stays on the right the whole way down.
import {
  launchInstance, orbitInstance, playOrbitClient, refreshLauncherData, spotlightInstance, stopInstance,
} from '../actions.js';
import { openNewInstanceDialog } from '../dialogs/new-instance.js';
import { revealInstanceFolder } from './instance/shared.js';
import { navigate } from '../router.js';
import { prefs, store, activeAccount } from '../store.js';
import { launcherAvailability } from '../load-state.js';
import { mountAdventCalendar } from '../components/advent-calendar.js';
import { adventSeason, adventNow } from '../advent.js';
import { friendName, friendStatus } from '../friends.js';
import { callFriend, inCall, partySupported } from '../party.js';
import { paintScenes } from '../lobby-art.js';
import { html, icon, loaderLabel, playerHead, relativeTime, setHtml, showMenu, spinner } from '../ui.js';

const ORBIT_PLACEHOLDER = {
  id: '__orbit-client', name: 'Orbit Client', gameVersion: '1.21.11',
  loader: 'fabric', modCount: 0, tags: ['orbit-client'], placeholder: true,
};

function instances() {
  const list = [...store.state.instances].sort((a, b) =>
    new Date(b.lastPlayed ?? 0) - new Date(a.lastPlayed ?? 0) || a.name.localeCompare(b.name));
  const orbit = orbitInstance();
  return [orbit ?? ORBIT_PLACEHOLDER, ...list.filter((item) => item.id !== orbit?.id)];
}

function selectedInstance() {
  const list = instances();
  const id = prefs.get('play.selected', null) ?? spotlightInstance()?.id;
  return list.find((item) => item.id === id) ?? list[0];
}

const byId = (id) => instances().find((item) => item.id === id);
const shortVersion = (v = '') => v.replace(/^1\./, '');
const scene = (item, w, h, cls = '') => html`<canvas class="${cls}" data-scene="${item.id}" width="${w}" height="${h}" aria-hidden="true"></canvas>`;

export function render(root) {
  root.classList.add('page-play', 'lobby-page');
  document.documentElement.classList.add('is-lobby');
  const view = document.getElementById('view');

  setHtml(root, html`
    <section class="lobby-sec lobby-play" data-sec="play" aria-label="Play">
      <div class="lobby-stage">
        <div class="playbar lg" data-playbar></div>
        <button class="lobby-hint" data-to="instances">Instances ${icon('chevron-down', 'icon-sm')}</button>
      </div>
    </section>
    <section class="lobby-sec" data-sec="instances" aria-labelledby="lobby-inst-h">
      <h2 class="lobby-h" id="lobby-inst-h">Your instances</h2>
      <div data-shelf></div>
      <h3 class="lobby-rowh">Start something new</h3>
      <div class="lobby-shelf is-new">
        <button class="lobby-new" data-new><span class="lobby-new-art">${icon('plus')}</span><b>New instance</b><small>Pick a version and loader</small></button>
        <button class="lobby-new" data-import><span class="lobby-new-art">${icon('download')}</span><b>Import</b><small>From another launcher or a modpack file</small></button>
        <button class="lobby-new" data-go="/discover/modpack"><span class="lobby-new-art">${icon('package')}</span><b>Modpacks</b><small>Browse in Discover</small></button>
      </div>
      ${adventSeason(adventNow()) !== 'off' && html`<section class="lobby-advent lobby-solid" data-advent aria-labelledby="home-side-heading"></section>`}
    </section>
    <section class="lobby-sec" data-sec="customize" aria-label="Selected instance"><div data-customize></div></section>
    <section class="lobby-sec" data-sec="settings" aria-labelledby="lobby-set-h">
      <h2 class="lobby-h" id="lobby-set-h">Settings</h2>
      <div class="lobby-settings" data-settings></div>
    </section>`);

  const playbar = root.querySelector('[data-playbar]');
  const shelf = root.querySelector('[data-shelf]');
  const customize = root.querySelector('[data-customize]');
  const adventEl = root.querySelector('[data-advent]');
  const disposeAdvent = adventEl ? mountAdventCalendar(adventEl) : () => {};
  let disposeSettings = () => {};
  import('./settings.js').then(({ mountSettings }) => {
    if (!root.isConnected) return;
    disposeSettings = mountSettings(root.querySelector('[data-settings]'), () => view.scrollTo({ top: 0, behavior: 'smooth' })) ?? (() => {});
  });

  // ---------- friends (fixed, outside the page so page transitions don't move it) ----------
  const friendsEl = document.createElement('aside');
  friendsEl.className = 'lobby-friends lg';
  friendsEl.setAttribute('aria-label', 'Friends');
  document.querySelector('.app').append(friendsEl);
  let filter = '';

  function drawFriends() {
    const social = store.state.social;
    const signedIn = !!activeAccount();
    const all = social.friends ?? [];
    const match = (f) => !filter || friendName(f).toLowerCase().includes(filter);
    const online = all.filter((f) => f.online && match(f)).sort((a, b) => friendName(a).localeCompare(friendName(b)));
    const offline = all.filter((f) => !f.online && match(f)).sort((a, b) => friendName(a).localeCompare(friendName(b)));
    const canCall = partySupported();
    const row = (f) => {
      const unread = store.state.unread.get(f.uuid) ?? 0;
      return html`<div class="lf-row ${f.online ? '' : 'is-off'}">
        <span class="lf-head">${playerHead({ uuid: f.uuid, username: friendName(f) }, 30)}</span>
        <span class="lf-who"><b class="truncate">${friendName(f)}</b><small class="truncate"><i></i>${f.online ? friendStatus(f) : 'Offline'}</small></span>
        <span class="lf-acts">
          ${f.online && canCall && !inCall(f.uuid) && html`<button class="lf-btn" data-call="${f.uuid}" aria-label="Call ${friendName(f)}" data-tip="Call">${icon('phone')}</button>`}
          <button class="lf-btn" data-chat="${f.uuid}" aria-label="Chat with ${friendName(f)}" data-tip="Chat">${icon('chat')}${unread > 0 && html`<span class="lf-unread">${unread}</span>`}</button>
        </span>
      </div>`;
    };
    const focused = document.activeElement?.matches?.('.lobby-friends [data-filter]');
    setHtml(friendsEl, html`
      <header class="lf-top"><b>Friends</b>${signedIn && social.loaded && html`<span>${all.filter((f) => f.online).length} online</span>`}<button class="lf-btn lf-add lg" data-go="/friends" aria-label="Add friends" data-tip="Add friends">${icon('user-plus')}</button></header>
      ${!signedIn ? html`<p class="lf-empty">Sign in to see your friends.</p>`
        : !social.loaded ? html`<p class="lf-empty">${social.error || 'Loading friends…'}</p>`
        : !all.length ? html`<p class="lf-empty">No friends yet.<button class="lf-link" data-go="/friends">Add a friend</button></p>`
        : html`
          <label class="lf-search">${icon('search', 'icon-sm')}<input data-filter placeholder="Find a friend" value="${filter}" aria-label="Find a friend"></label>
          <div class="lf-list">
            ${online.length > 0 && html`<div class="lf-grp">Online</div>${online.map(row)}`}
            ${offline.length > 0 && html`<div class="lf-grp">Offline</div>${offline.map(row)}`}
            ${!online.length && !offline.length && html`<p class="lf-empty">No one called “${filter}”.</p>`}
          </div>`}`);
    if (focused) {
      const input = friendsEl.querySelector('[data-filter]');
      input?.focus();
      input?.setSelectionRange(input.value.length, input.value.length);
    }
  }

  // ---------- the play bar ----------
  const select = (id) => {
    prefs.set('play.selected', id);
    draw();
  };

  function draw() {
    const availability = launcherAvailability(store.state);
    const known = availability.instances === 'ready';
    const selected = selectedInstance();
    const running = store.state.running.has(selected.id);
    const launching = store.state.launching.has(selected.id) || (selected.placeholder && store.state.orbitInstalling);
    const needsInstall = selected.placeholder || selected.installed === false;

    setHtml(playbar, html`
      <button class="pick" data-switch aria-haspopup="menu" ${!known ? 'disabled' : ''}>
        ${scene(selected, 88, 88, 'pick-art')}
        <span class="pick-text"><small>Instance</small><b class="truncate">${known ? selected.name : 'Loading…'}</b></span>
        ${icon('chevron-down', 'pick-chev')}
      </button>
      <span class="playbar-sep"></span>
      <button class="pick" data-version aria-haspopup="menu" ${!known ? 'disabled' : ''}>
        <span class="vpill">${shortVersion(selected.gameVersion)}</span>
        <span class="pick-text"><small>Version</small><b>${loaderLabel(selected.loader)} ${selected.gameVersion}</b></span>
        ${icon('chevron-down', 'pick-chev')}
      </button>
      ${running
        ? html`<button class="play-btn is-stop" data-stop="${selected.id}">${icon('square', 'icon-fill')} Stop</button>`
        : !availability.canLaunch
          ? html`<button class="play-btn" data-retry-data ${store.state.refreshingData || !availability.unavailable ? 'disabled' : ''}>${availability.unavailable ? html`${icon('refresh')} Retry` : html`${spinner()} Loading`}</button>`
          : html`<button class="play-btn" data-launch ${launching ? 'disabled' : ''}>${launching ? spinner() : icon('play', 'icon-fill')}${launching ? 'Starting' : needsInstall ? 'Install' : 'Play'}</button>`}`);

    const left = shelf.querySelector('.lobby-shelf')?.scrollLeft ?? 0;
    const list = instances();
    setHtml(shelf, html`
      <h3 class="lobby-rowh">Jump back in <span>${known ? list.length : ''}</span></h3>
      <div class="lobby-shelf" data-scroll-x>
        ${list.map((item) => html`<button class="lobby-tile ${item.id === selected.id ? 'is-selected' : ''}" data-select="${item.id}" aria-pressed="${item.id === selected.id}">
          <span class="lobby-art">${scene(item, 300, 180)}
            ${store.state.running.has(item.id) ? html`<span class="lobby-badge lg">${icon('play', 'icon-fill')} Playing</span>`
              : item.id === selected.id && html`<span class="lobby-badge lg">${icon('check')} Selected</span>`}
          </span>
          <b class="truncate">${item.name}</b>
          <small>${loaderLabel(item.loader)} ${item.gameVersion}${item.placeholder ? ' · not installed' : item.modCount ? ` · ${item.modCount} ${item.modCount === 1 ? 'mod' : 'mods'}` : ''}${item.lastPlayed ? ` · played ${relativeTime(item.lastPlayed)}` : ''}</small>
        </button>`)}
      </div>`);
    shelf.querySelector('.lobby-shelf').scrollLeft = left;
    paintScenes(root, byId);
    drawCustomize(selected);
  }

  // ---------- the selected instance, in place ----------
  let customizedId = null;
  let disposeInstance = () => {};
  function drawCustomize(selected) {
    if (customizedId === selected.id) return;
    customizedId = selected.id;
    disposeInstance();
    disposeInstance = () => {};
    if (selected.placeholder) {
      setHtml(customize, html`<div class="lobby-solid lobby-placeholder">
        ${scene(selected, 128, 128, 'lobby-ph-art')}
        <div><h2 class="lobby-h">Orbit Client</h2><p>Install it to change its mods, worlds and settings here.</p></div>
        <button class="play-btn is-small" data-launch>${icon('download')} Install</button>
      </div>`);
      paintScenes(customize, byId);
      return;
    }
    customize.replaceChildren();
    const holder = document.createElement('div');
    holder.className = 'lobby-instance';
    customize.append(holder);
    const token = selected.id;
    import('./instance.js').then(async (page) => {
      if (customizedId !== token || !root.isConnected) return;
      const cleanup = await page.render(holder, { id: token, embedded: true });
      if (customizedId !== token || !root.isConnected) return void cleanup?.();
      disposeInstance = typeof cleanup === 'function' ? cleanup : () => {};
    });
  }

  // ---------- scrolling: the lobby slides up and the world blurs away ----------
  const setHeight = () => document.documentElement.style.setProperty('--lobby-h', `${view.clientHeight}px`);
  const onScroll = () => {
    const p = Math.min(1, view.scrollTop / Math.max(1, view.clientHeight));
    document.documentElement.style.setProperty('--lobby-p', p.toFixed(3));
  };
  const resize = new ResizeObserver(() => { setHeight(); onScroll(); });
  resize.observe(view);
  view.addEventListener('scroll', onScroll, { passive: true });
  setHeight();
  onScroll();

  const launchSelected = () => {
    const selected = selectedInstance();
    return selected.tags?.includes('orbit-client') ? playOrbitClient() : launchInstance(selected.id);
  };

  const versionMenu = (anchor) => {
    const selected = selectedInstance();
    const versions = new Map();
    for (const item of instances()) {
      const key = `${item.loader}|${item.gameVersion}`;
      if (!versions.has(key)) versions.set(key, item);
    }
    showMenu(anchor, [
      { header: 'Play a version' },
      ...[...versions.values()].map((item) => ({
        label: `${loaderLabel(item.loader)} ${item.gameVersion}`,
        trail: item.loader === selected.loader && item.gameVersion === selected.gameVersion ? 'Selected' : item.name,
        onSelect: () => select(item.id),
      })),
      { separator: true },
      { label: 'Another version', icon: 'plus', onSelect: () => openNewInstanceDialog() },
    ], { placement: 'above' });
  };

  const onClick = (event) => {
    const target = event.target;
    if (target.closest('button:disabled')) return;
    if (target.closest('[data-retry-data]')) return refreshLauncherData();
    const go = target.closest('[data-go]');
    if (go) return navigate(go.dataset.go);
    const to = target.closest('[data-to]');
    if (to) return root.querySelector(`[data-sec="${to.dataset.to}"]`)?.scrollIntoView({ behavior: 'smooth' });
    if (target.closest('[data-new]')) return openNewInstanceDialog();
    if (target.closest('[data-import]')) return showMenu(target.closest('[data-import]'), [
      { label: 'From another launcher', icon: 'folder-input', onSelect: async () => (await import('../dialogs/import-launcher.js')).openImportLauncherDialog() },
      { label: 'Modpack file', icon: 'archive', onSelect: async () => (await import('../dialogs/import-modpack.js')).openImportModpackDialog() },
    ], { placement: 'above' });
    const tile = target.closest('[data-select]');
    if (tile) return select(tile.dataset.select);
    const switcher = target.closest('[data-switch]');
    if (switcher) return showMenu(switcher, [
      { header: 'Choose an instance' },
      ...instances().map((item) => ({ label: item.name, trail: item.id === selectedInstance().id ? 'Selected' : `${loaderLabel(item.loader)} ${item.gameVersion}`, onSelect: () => select(item.id) })),
      { separator: true }, { label: 'New instance', icon: 'plus', onSelect: () => openNewInstanceDialog() },
    ], { placement: 'above' });
    const version = target.closest('[data-version]');
    if (version) return versionMenu(version);
    if (target.closest('[data-launch]')) return launchSelected();
    const stop = target.closest('[data-stop]');
    if (stop) return stopInstance(stop.dataset.stop, selectedInstance().name);
  };

  const onDblClick = (event) => {
    const tile = event.target.closest('[data-select]');
    if (tile) { select(tile.dataset.select); launchSelected(); }
  };

  const onContextMenu = (event) => {
    const tile = event.target.closest('[data-select]');
    const item = tile && store.state.instances.find((instance) => instance.id === tile.dataset.select);
    if (!item) return;
    event.preventDefault();
    showMenu(tile, [
      { header: item.name },
      { label: 'Play', icon: 'play', onSelect: () => launchInstance(item.id) },
      { label: 'Open folder', icon: 'folder', onSelect: () => revealInstanceFolder(item.id) },
      { label: 'Open full page', icon: 'external', onSelect: () => navigate(`/instance/${item.id}`) },
    ]);
  };

  // Mouse wheel over a shelf scrolls it sideways only while it can still move that way.
  const onWheel = (event) => {
    const row = event.target.closest('[data-scroll-x]');
    if (!row || Math.abs(event.deltaX) > Math.abs(event.deltaY) || !event.shiftKey) return;
    row.scrollLeft += event.deltaY;
    event.preventDefault();
  };

  const onFriendsClick = (event) => {
    const t = event.target;
    const go = t.closest('[data-go]');
    if (go) return navigate(go.dataset.go);
    const call = t.closest('[data-call]');
    const friend = (uuid) => store.state.social.friends.find((f) => f.uuid === uuid);
    if (call && friend(call.dataset.call)) return callFriend(friend(call.dataset.call));
    const chat = t.closest('[data-chat]');
    if (chat) return navigate(`/friends?chat=${encodeURIComponent(chat.dataset.chat)}`);
  };
  const onFriendsInput = (event) => {
    if (!event.target.matches('[data-filter]')) return;
    filter = event.target.value.trim().toLowerCase();
    drawFriends();
  };

  root.addEventListener('click', onClick);
  root.addEventListener('dblclick', onDblClick);
  root.addEventListener('contextmenu', onContextMenu);
  root.addEventListener('wheel', onWheel, { passive: false });
  friendsEl.addEventListener('click', onFriendsClick);
  friendsEl.addEventListener('input', onFriendsInput);
  draw();
  drawFriends();
  const off = store.on(['instances', 'instancesLoaded', 'loadErrors', 'refreshingData', 'accounts', 'running', 'runningCounts', 'launching', 'settings', 'orbitInstalling'], draw);
  const offFriends = store.on(['social', 'unread', 'party', 'accounts'], drawFriends);
  return () => {
    off();
    offFriends();
    disposeAdvent();
    disposeSettings();
    disposeInstance();
    resize.disconnect();
    view.removeEventListener('scroll', onScroll);
    friendsEl.remove();
    document.documentElement.classList.remove('is-lobby');
    document.documentElement.style.removeProperty('--lobby-p');
    root.removeEventListener('click', onClick);
    root.removeEventListener('dblclick', onDblClick);
    root.removeEventListener('contextmenu', onContextMenu);
    root.removeEventListener('wheel', onWheel);
  };
}
