// The pattern a framed page follows: it learns which websites may frame it from its
// instance's well-known file (`embedSites`), and answers a message only from the window
// that frames it, on one of those websites.
// https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame
const app = location.pathname.split('/')[2];
const sites = fetch(`/app/${app}/.well-known/calimero.json`)
  .then((r) => r.json())
  .then((w) => w.embedSites ?? []);

/** Whether `origin` is one of `sites`, a `https://*.` site naming its subdomains. */
const listed = (list, origin) =>
  list.some((s) =>
    s.startsWith('https://*.') ? origin.startsWith('https://') && origin.endsWith(s.slice(9)) : s === origin,
  );

window.addEventListener('message', async (e) => {
  if (e.source !== window.parent) return;
  const list = await sites;
  if (!listed(list, e.origin)) return;
  document.getElementById('state').textContent = `framed by ${e.origin}`;
  e.source.postMessage({ page: document.title, got: e.data, embedSites: list }, e.origin);
});
