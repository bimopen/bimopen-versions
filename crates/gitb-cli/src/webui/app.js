// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  const token = window.location.hash.slice(1);
  const status = document.querySelector("#status");
  const branchList = document.querySelector("#branches");
  const historyList = document.querySelector("#history");
  const olderButton = document.querySelector("#older");
  let selectedBranch = "";
  let nextOffset = null;

  const el = (tag, className, value) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (value !== undefined) node.textContent = value;
    return node;
  };

  async function api(path) {
    const response = await fetch(path, {
      headers: { Authorization: `Bearer ${token}` },
      credentials: "omit",
      cache: "no-store",
    });
    if (!response.ok) throw new Error(await response.text());
    return response.json();
  }

  function showError(error) {
    status.textContent = `Unable to load repository data: ${error.message}`;
    status.classList.add("error");
  }

  async function loadBranches() {
    const data = await api("/api/branches");
    branchList.replaceChildren();
    document.querySelector("#branch-count").textContent = String(data.branches.length);
    for (const branch of data.branches) {
      const item = el("li");
      const button = el("button", "branch");
      button.type = "button";
      button.setAttribute("aria-current", branch.name === selectedBranch ? "page" : "false");
      button.append(el("span", "branch-name", branch.name));
      button.append(el("span", "branch-head", branch.head ? branch.head.slice(0, 12) : "empty"));
      button.addEventListener("click", () => selectBranch(branch.name));
      item.append(button);
      branchList.append(item);
    }
    document.querySelector("#project-title").textContent = "Local GitB repository";
    if (!selectedBranch || !data.branches.some((branch) => branch.name === selectedBranch)) {
      selectedBranch = data.branches.find((branch) => branch.name === "main")?.name ?? data.branches[0]?.name ?? "";
    }
    if (selectedBranch) await selectBranch(selectedBranch);
    else {
      historyList.replaceChildren(el("p", "empty", "This repository has no branches."));
      document.querySelector("#history-title").textContent = "No branch selected";
      status.textContent = "Connected. No local branch is available.";
    }
  }

  async function selectBranch(name) {
    selectedBranch = name;
    nextOffset = null;
    historyList.replaceChildren();
    for (const button of branchList.querySelectorAll(".branch")) {
      button.setAttribute("aria-current", button.querySelector(".branch-name").textContent === name ? "page" : "false");
    }
    document.querySelector("#history-title").textContent = name;
    await loadHistory(0, true);
  }

  async function loadHistory(offset, replace) {
    try {
      const query = new URLSearchParams({ branch: selectedBranch, offset: String(offset), limit: "30" });
      const data = await api(`/api/history?${query}`);
      if (replace) historyList.replaceChildren();
      document.querySelector("#history-count").textContent = `${data.total_revisions} revisions`;
      for (const revision of data.revisions) {
        const card = el("article", "revision");
        const heading = el("div", "revision-heading");
        heading.append(el("code", "revision-id", revision.revision.slice(0, 16)));
        heading.append(el("span", "parent-count", `${revision.parents.length} parent${revision.parents.length === 1 ? "" : "s"}`));
        card.append(heading);
        card.append(el("p", "message", revision.message || "(no message)"));
        const meta = el("div", "revision-meta");
        meta.append(el("span", "", `Transaction ${revision.transaction.slice(0, 12)}`));
        meta.append(el("code", "full-id", revision.revision));
        card.append(meta);
        historyList.append(card);
      }
      if (replace && data.revisions.length === 0) historyList.append(el("p", "empty", "This branch has no revisions."));
      nextOffset = data.next_offset;
      olderButton.hidden = nextOffset === null;
      status.textContent = "Connected. Repository data stays on this computer.";
      status.classList.remove("error");
    } catch (error) {
      showError(error);
    }
  }

  async function loadReviews() {
    const container = document.querySelector("#reviews");
    container.replaceChildren();
    try {
      const data = await api("/api/reviews");
      if (data.reviews.length === 0) {
        container.append(el("p", "empty", "There are no local review proposals."));
        return;
      }
      for (const review of data.reviews) {
        const card = el("article", "review-card");
        const top = el("div", "revision-heading");
        top.append(el("h3", "", review.title));
        top.append(el("span", "status-pill", review.status));
        card.append(top);
        card.append(el("p", "muted", `${review.source_branch} → ${review.destination_branch}`));
        card.append(el("code", "full-id", review.head));
        container.append(card);
      }
    } catch (error) {
      container.append(el("p", "error", error.message));
    }
  }

  document.querySelector("#refresh").addEventListener("click", () => loadBranches().catch(showError));
  olderButton.addEventListener("click", () => {
    if (nextOffset !== null) loadHistory(nextOffset, false);
  });
  for (const tab of document.querySelectorAll(".tab")) {
    tab.addEventListener("click", () => {
      const panel = tab.dataset.panel;
      document.querySelectorAll(".tab").forEach((item) => item.classList.toggle("selected", item === tab));
      document.querySelector("#code-panel").hidden = panel !== "code";
      document.querySelector("#reviews-panel").hidden = panel !== "reviews";
      if (panel === "reviews") loadReviews();
    });
  }

  if (!/^[0-9a-f]{64}$/.test(token)) {
    status.textContent = "This page needs the private session link printed by gitb web. Close it and reopen that link.";
    status.classList.add("error");
    return;
  }
  loadBranches().catch(showError);
})();
