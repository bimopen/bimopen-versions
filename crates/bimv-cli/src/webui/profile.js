// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  "use strict";
  const token = window.location.hash.slice(1);
  const byId = (id) => document.getElementById(id);
  const status = byId("profile-status");
  const search = byId("repository-search");
  const filter = byId("repository-filter");
  const sort = byId("repository-sort");
  const list = byId("repository-list");
  const featured = byId("profile-featured");
  const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
  const repositoriesTab = new URLSearchParams(window.location.search).get("tab") === "repositories";

  function element(tag, classes, text) {
    const node = document.createElement(tag);
    if (classes) node.className = classes;
    if (text) node.textContent = text;
    return node;
  }

  function repositoryItem(repository) {
    const item = element("li", "profile-repository");
    const marker = element("span", "profile-repository-mark", "◇");
    marker.setAttribute("aria-hidden", "true");
    const body = element("div", "profile-repository-body");
    const name = element("a", "profile-repository-name", repository.title);
    name.href = `${repository.href}#${token}`;
    body.append(name);
    if (repository.description) body.append(element("p", "profile-repository-description", repository.description));
    const meta = element("div", "profile-repository-meta");
    if (repository.model_name) meta.append(element("span", "profile-model-name", repository.model_name));
    if (repository.featured && repositoriesTab) meta.append(element("span", "profile-featured-label", "Featured"));
    if (meta.childElementCount > 0) body.append(meta);
    item.append(marker, body);
    return item;
  }

  function renderRepositories(repositories) {
    const query = search.value.trim().toLocaleLowerCase();
    const candidates = repositories.filter((repository) => {
      if (filter.value === "featured" && !repository.featured) return false;
      return [repository.title, repository.description, repository.model_name]
        .some((value) => value?.toLocaleLowerCase().includes(query));
    });
    const order = sort.value === "desc" ? -1 : 1;
    candidates.sort((a, b) => order * collator.compare(a.title, b.title));
    list.replaceChildren(...candidates.map(repositoryItem));
    const count = candidates.length;
    byId("repository-results").textContent = count ? `${count} ${count === 1 ? "repository" : "repositories"}` : "No matching repositories.";
  }

  async function load() {
    if (!/^[0-9a-f]{64}$/.test(token)) {
      throw new Error("Open the private session link printed by bimv web.");
    }
    const response = await fetch("/api/profile", {
      headers: { Authorization: `Bearer ${token}` }, credentials: "omit", cache: "no-store",
    });
    if (!response.ok) throw new Error(await response.text());
    const { profile, repositories } = await response.json();
    document.title = `${profile.name} · BIMopen Versions`;
    byId("profile-avatar").textContent = profile.name.split(/\s+/u).slice(0, 2)
      .map((word) => [...word][0].toLocaleUpperCase()).join("");
    byId("profile-name").textContent = profile.name;
    byId("profile-handle").textContent = `@${profile.handle}`;
    byId("profile-bio").textContent = profile.bio || "";
    byId("profile-bio").hidden = !profile.bio;
    byId("profile-count").textContent = repositories.length.toLocaleString();
    const overviewLink = byId("profile-overview-link");
    const repositoriesLink = byId("profile-repositories-link");
    overviewLink.href = `/profile#${token}`;
    repositoriesLink.href = `/profile?tab=repositories#${token}`;
    byId("profile-browse").href = repositoriesLink.href;
    (repositoriesTab ? repositoriesLink : overviewLink).setAttribute("aria-current", "page");
    byId("profile-overview").hidden = repositoriesTab;
    byId("profile-repositories").hidden = !repositoriesTab;
    if (repositoriesTab) {
      search.addEventListener("input", () => renderRepositories(repositories));
      filter.addEventListener("change", () => renderRepositories(repositories));
      sort.addEventListener("change", () => renderRepositories(repositories));
      renderRepositories(repositories);
    } else {
      const pins = repositories.filter((repository) => repository.featured);
      featured.replaceChildren(...pins.map(repositoryItem));
      if (!pins.length) featured.append(element("li", "profile-empty", "No featured repositories yet."));
    }
    byId("profile-content").hidden = false;
    status.hidden = true;
  }
  load().catch((error) => { status.textContent = error.message || "Unable to open the profile."; });
})();
