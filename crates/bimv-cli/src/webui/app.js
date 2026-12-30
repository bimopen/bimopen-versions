// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  const token = window.location.hash.slice(1);
  const apiPrefix = window.location.pathname.slice(0, -1);
  const status = document.querySelector("#status");
  const branchList = document.querySelector("#branches");
  const branchFilter = document.querySelector("#branch-filter");
  const branchFilterEmpty = document.querySelector("#branch-filter-empty");
  const historyList = document.querySelector("#history");
  const referenceEvents = document.querySelector("#reference-events");
  const referenceEventList = document.querySelector("#reference-event-list");
  const referenceEventsMore = document.querySelector("#reference-events-more");
  let nextReferenceEvent = null;
  let referenceEventsLoaded = false;
  let referenceEventsRequest = 0;
  const olderButton = document.querySelector("#older");
  const compareBefore = document.querySelector("#compare-before");
  const compareAfter = document.querySelector("#compare-after");
  const compareButton = document.querySelector("#compare-branches");
  const compareRecordsButton = document.querySelector("#compare-records");
  const modelBack = document.querySelector("#model-back");
  const compareResults = document.querySelector("#compare-results");
  const branchHeads = new Map();
  let selectedBranch = "";
  let nextOffset = null;
  let historyRequest = 0;
  let loadedHistoryHead = null;
  let nextBranchAfter = null;
  let comparisonRows = [];
  let comparisonOffset = 0;
  let selectedReview = "";
  let nextReviewEvent = null;
  let nextReviewAfter = null;
  let selectedReviewHead = null;
  const pendingComments = new Map();
  const pendingClosures = new Map();
  const pendingReplacements = new Map();
  let projectId = null;
  let canWriteComments = false;
  let canOpenReviews = false;
  let pendingReview = null;
  let activePanel = "contents";
  let branchRequest = 0;
  let latestMessage = "";
  let documentFile = false;
  let markdownFile = false;
  let tableEndpoint = null;
  let documentRequest = null;
  let downloadRequest = null;
  let fileOpenRequest = 0;
  let latestRevisionDetails = null;
  let pngFile = false;
  let imageUrl = null;
  let imageComparison = null;
  let comparisonRequest = null;
  let visualComparison = null;
  const contentsBranch = document.querySelector("#contents-branch-select");
  const contentsModel = document.querySelector("#project-model-name");
  const contentsLatest = document.querySelector("#contents-latest");
  const modelViewer = window.BimvModelViewer.mount({ token, apiPrefix });

  const el = (tag, className, value) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (value !== undefined) node.textContent = value;
    return node;
  };

  async function api(path, options = {}) {
    const headers = { Authorization: `Bearer ${token}` };
    if (options.body !== undefined) headers["Content-Type"] = "application/json";
    const response = await fetch(apiPrefix + path, {
      ...options,
      headers,
      credentials: "omit",
      cache: "no-store",
    });
    if (!response.ok) {
      const error = new Error(await response.text());
      error.status = response.status;
      const retryAfter = response.headers.get("Retry-After");
      if (response.status === 503 && /^\d+$/.test(retryAfter ?? "")) {
        error.retryDelay = Math.min(5, Math.max(1, Number(retryAfter))) * 1000;
      }
      throw error;
    }
    return response.json();
  }

  function branchDisplayName(name) {
    const received = /^received\/(closure\/)?([0-9a-f]{64})$/.exec(name);
    if (!received) return name;
    const label = received[1] ? "Received revision" : "Received observation";
    return `${label} · ${received[2].slice(0, 12)}`;
  }

  function showError(error) {
    status.textContent = `Unable to load repository data: ${error.message}`;
    status.classList.add("error");
  }

  function isWorkingBranch(name) {
    return name !== "" && !/^(?:received|exchange|review|workflow|rebase)\//.test(name);
  }

  function updateReceivedComparisons() {
    const localHead = isWorkingBranch(selectedBranch) ? branchHeads.get(selectedBranch) : null;
    for (const action of branchList.querySelectorAll("[data-received-compare]")) {
      const receivedHead = branchHeads.get(action.dataset.receivedCompare);
      action.hidden = !localHead || !receivedHead || localHead === receivedHead;
      if (!action.hidden) action.textContent = `Compare with ${branchDisplayName(selectedBranch)}`;
    }
    for (const action of branchList.querySelectorAll("[data-received-review]")) {
      const receivedHead = branchHeads.get(action.dataset.receivedReview);
      action.hidden = !canOpenReviews || !localHead || !receivedHead || localHead === receivedHead;
    }
  }

  function compareReceivedBranch(receivedBranch) {
    if (!isWorkingBranch(selectedBranch)) return;
    const before = branchHeads.get(selectedBranch);
    const after = branchHeads.get(receivedBranch);
    if (!before || !after || before === after) return;
    const beforeLabel = branchDisplayName(selectedBranch);
    const afterLabel = branchDisplayName(receivedBranch);
    if (pngFile) compareImages(before, after, beforeLabel, afterLabel);
    else if (documentFile) compareText(before, after, beforeLabel, afterLabel);
    else openVisualComparison(before, after, beforeLabel, afterLabel, "code");
  }

  function reviewReceivedBranch(receivedBranch) {
    const destination = selectedBranch;
    const before = branchHeads.get(destination);
    const after = branchHeads.get(receivedBranch);
    if (!canOpenReviews || !isWorkingBranch(destination) || !before || !after || before === after) return;
    if (pendingReview) {
      showError(new Error("Retry the pending proposal before starting another review."));
      return;
    }
    document.querySelector("#review-detail").hidden = true;
    switchPanel("reviews");
    document.querySelector("#review-source").value = receivedBranch;
    document.querySelector("#review-destination").value = destination;
    refreshReviewDraftBases();
    document.querySelector("#review-create").hidden = false;
    document.querySelector("#review-title").focus();
  }

  async function loadBranches(after = null, append = false) {
    const request = ++branchRequest;
    const query = new URLSearchParams({ limit: "64" });
    if (after) query.set("after", after);
    const requestedSelection = append ? "" : selectedBranch;
    let data;
    let pinnedSelection = null;
    for (let attempt = 0; request === branchRequest; attempt++) {
      try {
        data = await api(`/api/branches?${query}`);
        if (request !== branchRequest) return;
        if (requestedSelection && data.next_after !== null &&
            !data.branches.some(branch => branch.name === requestedSelection)) {
          try {
            pinnedSelection = await api(`/api/branch?${new URLSearchParams({ name: requestedSelection })}`);
          } catch (error) {
            if (error.status !== 404) throw error;
          }
        }
        break;
      } catch (error) {
        if (request !== branchRequest) return;
        if (error.retryDelay === undefined) throw error;
        status.classList.remove("error");
        if (attempt === 2) {
          status.textContent = "Branch update is still busy. Select Refresh or retry loading the next page.";
          return;
        }
        status.textContent = "Branch update is busy. Retrying…";
        await new Promise(resolve => setTimeout(resolve, error.retryDelay));
      }
    }
    if (request !== branchRequest) return;
    let project = null;
    try {
      if (projectId === null) project = await api("/api/project");
    } catch (error) {
      if (request !== branchRequest) return;
      throw error;
    }
    if (request !== branchRequest || (!append && requestedSelection !== selectedBranch)) return;
    if (project) {
      projectId = project.project;
      canWriteComments = project.write_comments === true;
      canOpenReviews = project.open_reviews === true;
      referenceEvents.hidden = project.reference_events !== true;
      document.title = `${project.title} · BIMopen Versions`;
      document.querySelector("#project-title").textContent = project.title;
      document.querySelector("#project-id").textContent = projectId;
      contentsModel.textContent = project.model_name;
      markdownFile = /\.(?:md|markdown)$/i.test(project.model_name);
      tableEndpoint = /\.tsv$/i.test(project.model_name) ? "file-tsv"
        : /\.csv$/i.test(project.model_name) ? "file-csv" : null;
      documentFile = markdownFile || tableEndpoint || /\.txt$/i.test(project.model_name) || /^(?:readme|licen[cs]e)$/i.test(project.model_name);
      pngFile = /\.png$/i.test(project.model_name);
      document.querySelector("#project-file-kind").textContent = pngFile ? "Image" : tableEndpoint ? "Table" : documentFile ? "Document" : "Model";
      if (pngFile) {
        compareButton.textContent = "Compare images";
        compareRecordsButton.hidden = true;
        document.querySelector("#compare-title").textContent = "Compare image revisions";
        document.querySelector("#compare-help").textContent = "View two saved images side by side.";
      } else if (documentFile) {
        compareButton.textContent = "Compare text";
        compareRecordsButton.hidden = true;
        document.querySelector("#compare-title").textContent = "Compare document revisions";
        document.querySelector("#compare-help").textContent = "Compare two saved text files line by line.";
      }
      document.querySelector("#model-file-title").textContent = project.model_name;
    }
    const previousHead = branchHeads.get(selectedBranch);
    if (!append) {
      branchList.replaceChildren();
      branchHeads.clear();
    }
    const visibleBranches = pinnedSelection ? [pinnedSelection, ...data.branches] : data.branches;
    for (const branch of visibleBranches) {
      if (branchHeads.has(branch.name)) continue;
      branchHeads.set(branch.name, branch.head);
      const item = el("li");
      const label = branchDisplayName(branch.name);
      item.dataset.branchName = `${branch.name} ${label}`.toLocaleLowerCase();
      const button = el("button", "branch");
      button.type = "button";
      button.dataset.branchRef = branch.name;
      button.title = branch.name;
      button.setAttribute("aria-current", branch.name === selectedBranch ? "page" : "false");
      button.append(el("span", "branch-name", label));
      button.append(el("span", "branch-head", branch.head ? "Has saved revisions" : "No saved revision"));
      button.addEventListener("click", () => selectBranch(branch.name));
      item.append(button);
      if (branch.head) {
        const technical = el("details", "branch-technical");
        technical.append(el("summary", "", "Current revision ID"));
        technical.append(el("code", "full-id", branch.head));
        item.append(technical);
        if (branch.name.startsWith("received/")) {
          const compare = el("button", "inline-action branch-comparison");
          compare.type = "button";
          compare.hidden = true;
          compare.dataset.receivedCompare = branch.name;
          compare.addEventListener("click", () => compareReceivedBranch(branch.name));
          const review = el("button", "inline-action branch-comparison", "Start local review");
          review.type = "button";
          review.hidden = true;
          review.dataset.receivedReview = branch.name;
          review.addEventListener("click", () => reviewReceivedBranch(branch.name));
          item.append(compare, review);
        }
      }
      branchList.append(item);
    }
    contentsBranch.replaceChildren();
    for (const name of branchHeads.keys()) {
      const option = el("option", "", branchDisplayName(name));
      option.value = name;
      option.title = name;
      contentsBranch.append(option);
    }
    contentsBranch.disabled = branchHeads.size === 0;
    applyBranchFilter();
    nextBranchAfter = data.next_after;
    document.querySelector("#branches-older").hidden = nextBranchAfter === null;
    document.querySelector("#contents-older").hidden = nextBranchAfter === null;
    const count = branchHeads.size;
    const loaded = nextBranchAfter !== null ? " loaded" : "";
    document.querySelector("#contents-about").textContent = `${count}${loaded} branch reference${count === 1 ? "" : "s"}.`;
    const saved = [...branchHeads].filter(([, head]) => head);
    const firstWorking = saved.find(([name]) => isWorkingBranch(name))?.[0];
    const name = branchHeads.has(selectedBranch) ? selectedBranch
      : branchHeads.get("main") ? "main"
      : firstWorking ?? saved[0]?.[0] ?? (branchHeads.has("main") ? "main" : branchHeads.keys().next().value ?? "");
    if (name === selectedBranch && branchHeads.has(name) && branchHeads.get(name) === previousHead) {
      contentsBranch.value = name;
      refreshComparisonChoices();
      updateReceivedComparisons();
    } else {
      selectBranch(name);
    }
    status.textContent = "Connected to the local repository.";
    status.classList.remove("error");
  }

  function markdownFragment(nodes) {
    const tags = new Set(["p", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "pre",
      "ul", "ol", "li", "em", "strong", "hr", "br", "table", "thead", "tr", "th", "td"]);
    const output = document.createDocumentFragment();
    const stack = [output];
    for (const node of nodes) {
      const parent = stack.at(-1);
      if (node.op === "open" && tags.has(node.tag)) {
        const child = document.createElement(node.tag);
        if (node.tag === "ol" && Number.isSafeInteger(node.start)) child.start = node.start;
        if (node.tag === "thead") {
          parent.append(child);
          // The parser emits header cells directly inside the table head.
          stack.push(child.insertRow());
        } else {
          const container = node.tag === "tr" && parent.tagName === "TABLE"
            ? parent.tBodies[0] || parent.createTBody()
            : parent;
          container.append(child);
          stack.push(child);
        }
      } else if (node.op === "close" && stack.length > 1) {
        stack.pop();
      } else if (node.op === "text") {
        parent.append(document.createTextNode(node.text));
      } else if (node.op === "code") {
        parent.append(el("code", "", node.text));
      } else {
        throw new Error("Invalid Markdown preview.");
      }
    }
    if (stack.length !== 1) throw new Error("Incomplete Markdown preview.");
    return output;
  }

  function setViewerBack(button, panel) {
    const labels = { contents: "Project files", code: "History", changes: "Compare revisions", reviews: "Review" };
    button.dataset.openPanel = panel;
    button.textContent = `← ${labels[panel]}`;
  }

  function clearDocumentImage() {
    const image = document.querySelector("#document-image");
    image.hidden = true;
    image.removeAttribute("src");
    if (imageUrl !== null) URL.revokeObjectURL(imageUrl);
    imageUrl = null;
  }

  async function downloadFile(revision, filename, button, info) {
    downloadRequest?.abort();
    const request = new AbortController();
    downloadRequest = request;
    button.disabled = true;
    try {
      const response = await fetch(`${apiPrefix}/api/file-download?${new URLSearchParams({ revision })}`, {
        headers: { Authorization: `Bearer ${token}` },
        credentials: "omit", cache: "no-store", signal: request.signal,
      });
      if (!response.ok) throw new Error(await response.text());
      const blob = await response.blob();
      if (request.signal.aborted) return;
      const link = el("a");
      link.download = filename.replace(/[\\/:*?"<>|]/g, "_") || "saved-file";
      const url = URL.createObjectURL(blob);
      link.href = url;
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (error) {
      if (!request.signal.aborted) info.textContent = error.message || "Saved file could not be downloaded.";
    } finally {
      if (downloadRequest === request) {
        downloadRequest = null;
        button.disabled = false;
      }
    }
  }

  function csvTable(data) {
    const table = el("table", "document-csv-table");
    const header = el("tr");
    for (const heading of data.headings) {
      const cell = el("th", "", heading);
      cell.scope = "col";
      header.append(cell);
    }
    const headings = el("thead");
    headings.append(header);
    const body = el("tbody");
    for (const values of data.rows) {
      const row = el("tr");
      for (const value of values) row.append(el("td", "", value));
      body.append(row);
    }
    table.append(headings, body);
    return table;
  }

  async function openDocument(revision, branchLabel, returnPanel, source = !(markdownFile || tableEndpoint), downloadOnly = false) {
    documentRequest?.abort();
    downloadRequest?.abort();
    downloadRequest = null;
    clearDocumentImage();
    const request = new AbortController();
    documentRequest = request;
    const title = document.querySelector("#document-file-title");
    const info = document.querySelector("#document-status");
    const mode = document.querySelector("#document-mode");
    const text = document.querySelector("#document-text");
    const markdown = document.querySelector("#document-markdown");
    const csv = document.querySelector("#document-csv");
    title.textContent = contentsModel.textContent;
    document.querySelector("#document-revision").textContent = `${branchLabel} · ${revision.slice(0, 12)}`;
    info.textContent = pngFile ? "Reading saved image…"
      : source ? "Reading saved text…" : tableEndpoint ? "Reading saved table…" : "Formatting saved Markdown…";
    const download = document.querySelector("#document-download");
    download.disabled = false;
    download.onclick = () => downloadFile(revision, contentsModel.textContent, download, info);
    mode.hidden = !(markdownFile || tableEndpoint) || downloadOnly;
    mode.textContent = source ? (tableEndpoint ? "View table" : "View formatted Markdown") : "View source";
    mode.onclick = () => openDocument(revision, branchLabel, returnPanel, !source);
    setViewerBack(document.querySelector("#document-back"), returnPanel);
    text.hidden = markdown.hidden = csv.hidden = true;
    text.textContent = "";
    markdown.replaceChildren();
    csv.replaceChildren();
    switchPanel("document");
    title.focus();
    if (downloadOnly) {
      documentRequest = null;
      info.textContent = "Download this saved revision to open it.";
      return;
    }
    try {
      if (pngFile) {
        const blob = await savedPng(revision, request.signal);
        if (request.signal.aborted) return;
        const image = document.querySelector("#document-image");
        imageUrl = URL.createObjectURL(blob);
        image.alt = contentsModel.textContent;
        image.src = imageUrl;
        await image.decode();
        if (request.signal.aborted) return;
        image.hidden = false;
        info.textContent = `${image.naturalWidth} × ${image.naturalHeight} px`;
        return;
      }
      const endpoint = source ? "file-text" : (tableEndpoint || "file-markdown");
      const response = await fetch(`${apiPrefix}/api/${endpoint}?${new URLSearchParams({ revision })}`, {
        headers: { Authorization: `Bearer ${token}` },
        credentials: "omit", cache: "no-store", signal: request.signal,
      });
      if (!response.ok) throw new Error(await response.text());
      const body = source ? await response.text() : await response.json();
      if (request.signal.aborted) return;
      if (source) {
        text.textContent = body;
        text.hidden = false;
      } else if (tableEndpoint) {
        if (body.headings.length > 0) {
          csv.replaceChildren(csvTable(body));
          csv.hidden = false;
        }
        info.textContent = body.truncated ? "Showing the first 500 data rows. Download the saved file for all rows."
          : body.headings.length ? "" : "This revision contains an empty file.";
        return;
      } else {
        markdown.replaceChildren(markdownFragment(body));
        markdown.hidden = false;
      }
      info.textContent = body.length ? "" : "This revision contains an empty file.";
    } catch (error) {
      if (!request.signal.aborted) {
        if (pngFile) clearDocumentImage();
        info.textContent = error.message || "Saved file could not be read.";
      }
    } finally {
      if (documentRequest === request) documentRequest = null;
    }
  }

  async function openModel(revision, message = "", branchLabel = branchDisplayName(selectedBranch), returnPanel = "contents") {
    if (!revision) return;
    const request = ++fileOpenRequest;
    if (documentFile || pngFile) {
      openDocument(revision, branchLabel, returnPanel);
      return;
    }
    try {
      const details = latestRevisionDetails?.revision === revision
        ? latestRevisionDetails
        : await api(`/api/revision?${new URLSearchParams({ revision })}`);
      if (request !== fileOpenRequest) return;
      if (details.opaque_file) {
        openDocument(revision, branchLabel, returnPanel, true, true);
        return;
      }
    } catch (error) {
      if (request === fileOpenRequest) showError(error);
      return;
    }
    visualComparison = null;
    setViewerBack(modelBack, returnPanel);
    document.querySelector("#model-file-title").textContent = contentsModel.textContent;
    document.querySelector("#model-summary-branch").textContent = branchLabel;
    document.querySelector("#model-summary-revision").textContent = revision.slice(0, 12);
    document.querySelector("#model-summary-message").textContent = message || "Saved revision";
    modelViewer.selectRevision(projectId, revision, branchLabel);
    switchPanel("model");
    document.querySelector("#model-file-title").focus();
  }

  async function savedPng(revision, signal) {
    const response = await fetch(`${apiPrefix}/api/file-png?${new URLSearchParams({ revision })}`, {
      headers: { Authorization: `Bearer ${token}` },
      credentials: "omit", cache: "no-store", signal,
    });
    if (!response.ok) throw new Error(await response.text());
    if (response.headers.get("Content-Type") !== "image/png") throw new Error("Unexpected image type.");
    return response.blob();
  }

  function clearImageComparison() {
    if (imageComparison === null) return;
    imageComparison.request.abort();
    for (const url of imageComparison.urls) URL.revokeObjectURL(url);
    imageComparison = null;
    compareResults.replaceChildren();
    compareResults.hidden = true;
  }

  async function compareImages(before, after, beforeLabel, afterLabel) {
    clearImageComparison();
    const request = new AbortController();
    const urls = [];
    imageComparison = { request, urls };
    switchPanel("changes");
    compareResults.hidden = false;
    compareResults.replaceChildren(el("p", "muted", "Reading saved images…"));
    try {
      const pairs = [[before, beforeLabel, "Before"], [after, afterLabel, "After"]];
      const images = await Promise.all(pairs.map(async ([revision, label, side]) => {
        const blob = await savedPng(revision, request.signal);
        request.signal.throwIfAborted();
        const url = URL.createObjectURL(blob);
        urls.push(url);
        const image = el("img", "document-image");
        image.alt = `${side} · ${contentsModel.textContent}`;
        image.src = url;
        await image.decode();
        request.signal.throwIfAborted();
        const figure = el("figure", "image-comparison-revision");
        const caption = el("figcaption", "", `${side} · ${label} · ${revision.slice(0, 12)}`);
        caption.title = revision;
        caption.append(el("small", "muted", `${image.naturalWidth} × ${image.naturalHeight} px`));
        figure.append(caption, image);
        return figure;
      }));
      request.signal.throwIfAborted();
      const columns = el("div", "image-comparison");
      columns.append(...images);
      compareResults.replaceChildren(columns);
    } catch (error) {
      if (request.signal.aborted) return;
      clearImageComparison();
      compareResults.replaceChildren(el("p", "error", error.message || "Saved images could not be read."));
      compareResults.hidden = false;
    }
  }

  function cancelPendingComparison() {
    if (!comparisonRequest) return;
    comparisonRequest.abort();
    comparisonRequest = null;
    compareResults.replaceChildren();
    compareResults.hidden = true;
    updateComparisonButton();
  }

  function startComparison() {
    cancelPendingComparison();
    comparisonRequest = new AbortController();
    updateComparisonButton();
    return comparisonRequest;
  }

  function finishComparison(request) {
    if (comparisonRequest !== request) return;
    comparisonRequest = null;
    updateComparisonButton();
  }

  async function compareText(before, after, beforeLabel, afterLabel) {
    switchPanel("changes");
    const request = startComparison();
    compareResults.hidden = false;
    compareResults.replaceChildren(el("p", "muted", "Comparing saved text…"));
    try {
      const diff = await api(`/api/file-diff?${new URLSearchParams({ before, after })}`, { signal: request.signal });
      if (request.signal.aborted) return;
      const title = el("h3", "", `${beforeLabel} → ${afterLabel}`);
      const totals = el("p", "muted",
        !diff.added && !diff.removed ? "The saved texts are identical."
          : `${diff.added} added · ${diff.removed} removed`);
      const list = el("div", "text-diff");
      const more = el("button", "inline-action", "Show more lines");
      more.type = "button";
      let offset = 0;
      function appendLines() {
        const end = Math.min(offset + 150, diff.lines.length);
        for (; offset < end; offset++) {
          const line = diff.lines[offset];
          const kind = line.kind === "added" ? "added" : line.kind === "removed" ? "removed" : "same";
          const row = el("div", `text-diff-row ${kind}`);
          row.append(el("span", "text-line-number", String(line.before ?? "")));
          row.append(el("span", "text-line-number", String(line.after ?? "")));
          row.append(el("span", "text-line-marker", kind === "added" ? "+" : kind === "removed" ? "−" : ""));
          row.append(el("code", "", line.text.endsWith("\n") ? line.text.slice(0, -1) : line.text));
          if (!line.text.endsWith("\n")) row.append(el("span", "text-diff-eof", "No final newline"));
          list.append(row);
        }
        more.hidden = offset === diff.lines.length;
      }
      more.addEventListener("click", appendLines);
      compareResults.replaceChildren(title, totals, list, more);
      appendLines();
    } catch (error) {
      if (!request.signal.aborted) {
        compareResults.replaceChildren(el("p", "error", error.message));
      }
    } finally {
      finishComparison(request);
    }
  }

  function openVisualComparison(before, after, beforeLabel, afterLabel, returnPanel = "changes") {
    visualComparison = { before, after, beforeLabel, afterLabel, returnPanel };
    setViewerBack(modelBack, returnPanel);
    document.querySelector("#model-file-title").textContent = `3D comparison · ${contentsModel.textContent}`;
    modelViewer.selectComparison(projectId, before, after, beforeLabel, afterLabel);
    switchPanel("model");
    document.querySelector("#model-file-title").focus();
  }

  function switchPanel(panel) {
    fileOpenRequest += 1;
    const previousPanel = activePanel;
    activePanel = panel;
    const displayedTab = panel === "model" ? modelBack.dataset.openPanel
      : panel === "document" ? document.querySelector("#document-back").dataset.openPanel : panel;
    if (panel !== "changes") {
      clearImageComparison();
      cancelPendingComparison();
    }
    if (panel !== "document") {
      documentRequest?.abort();
      downloadRequest?.abort();
      clearDocumentImage();
    }
    document.querySelector("#document-panel").hidden = panel !== "document";
    for (const tab of document.querySelectorAll(".tab")) {
      const selected = tab.dataset.panel === displayedTab;
      tab.classList.toggle("selected", selected);
      tab.setAttribute("aria-pressed", String(selected));
    }
    document.querySelector("#contents-panel").hidden = panel !== "contents";
    document.querySelector("#model-panel").hidden = panel !== "model";
    document.querySelector("#changes-panel").hidden = panel !== "changes";
    document.querySelector("#code-panel").hidden = panel !== "code";
    document.querySelector("#reviews-panel").hidden = panel !== "reviews";
    if (panel === "reviews" && document.querySelector("#review-detail").hidden) loadReviews();
    const head = branchHeads.get(selectedBranch);
    if (panel === "code" && previousPanel !== "code" && head && head !== loadedHistoryHead) loadHistory(0, true);
    modelViewer.setActive(panel === "model");
  }

  function applyBranchFilter() {
    const query = branchFilter.value.trim().toLocaleLowerCase();
    let visible = 0;
    for (const item of branchList.children) {
      const matches = item.dataset.branchName.includes(query);
      item.hidden = !matches;
      if (matches) visible += 1;
    }
    const loaded = branchList.children.length;
    const count = document.querySelector("#branch-count");
    count.textContent = query ? `${visible}/${loaded}` : String(loaded);
    count.setAttribute("aria-label", query
      ? `${visible} matching branches out of ${loaded} loaded`
      : `${loaded} loaded branches`);
    count.title = query
      ? `${visible} matching branches out of ${loaded} loaded`
      : `${loaded} loaded branches`;
    branchFilterEmpty.hidden = !query || visible > 0;
  }

  function selectBranch(name) {
    fileOpenRequest += 1;
    latestRevisionDetails = null;
    selectedBranch = name;
    contentsBranch.value = name;
    updateReceivedComparisons();
    const head = branchHeads.get(name);
    document.querySelector("#project-model-entry").hidden = !head;
    document.querySelector("#contents-empty").hidden = Boolean(head);
    document.querySelector("#contents-history").disabled = !head;
    latestMessage = "";
    contentsLatest.textContent = head ? "Loading…" : "No saved revision";
    if (head) loadLatest(name, head);
    refreshComparisonChoices();
    historyRequest += 1;
    loadedHistoryHead = null;
    nextOffset = null;
    olderButton.hidden = true;
    historyList.replaceChildren();
    for (const button of branchList.querySelectorAll(".branch")) {
      button.setAttribute("aria-current", button.dataset.branchRef === name ? "page" : "false");
    }
    document.querySelector("#history-title").textContent = branchDisplayName(name) || "No branch selected";
    document.querySelector("#history-count").textContent = "";
    if (!head) historyList.append(el("p", "empty", "This branch has no revisions."));
    if (head && activePanel === "code") loadHistory(0, true);
  }

  async function loadLatest(branch, revision) {
    const isCurrent = () => branch === selectedBranch && branchHeads.get(branch) === revision;
    try {
      const latest = await api(`/api/revision?${new URLSearchParams({ revision })}`);
      if (!isCurrent()) return;
      latestRevisionDetails = latest;
      if (!documentFile && !pngFile) {
        document.querySelector("#project-file-kind").textContent = latest.opaque_file ? "File" : "Model";
      }
      latestMessage = latest.message;
      contentsLatest.textContent = latestMessage || "Saved revision";
    } catch (error) {
      if (!isCurrent()) return;
      contentsLatest.textContent = "Revision details unavailable";
      showError(error);
    }
  }

  const historyDistanceButton = document.querySelector("#compare-history");
  const historyDistanceStatus = document.querySelector("#compare-distance");
  let historyDistanceRequest = 0;
  let historyDistancePending = false;

  function clearHistoryDistance() {
    historyDistanceRequest += 1;
    historyDistancePending = false;
    historyDistanceStatus.hidden = true;
    updateComparisonButton();
  }

  async function showHistoryDistance() {
    const beforeBranch = compareBefore.value;
    const afterBranch = compareAfter.value;
    const before = branchHeads.get(beforeBranch);
    const after = branchHeads.get(afterBranch);
    if (historyDistanceButton.disabled || !before || !after) return;
    const request = ++historyDistanceRequest;
    historyDistancePending = true;
    historyDistanceStatus.textContent = "Reading branch histories…";
    historyDistanceStatus.hidden = false;
    updateComparisonButton();
    try {
      const pair = new URLSearchParams({ before, after });
      const response = await api(`/api/history-distance?${pair}`);
      if (request !== historyDistanceRequest) return;
      const { left_only, right_only, shared } = response.distance;
      historyDistanceStatus.textContent = `${branchDisplayName(beforeBranch)}: ${left_only} unique · ${branchDisplayName(afterBranch)}: ${right_only} unique · ${shared} shared`;
    } catch (error) {
      if (request === historyDistanceRequest) historyDistanceStatus.textContent = error.message;
    } finally {
      if (request === historyDistanceRequest) {
        historyDistancePending = false;
        updateComparisonButton();
      }
    }
  }

  function refreshComparisonChoices() {
    const choices = [...branchHeads].filter(([, head]) => head !== null);
    const previousBefore = compareBefore.value;
    const previousAfter = compareAfter.value;
    const fill = (select, preferred) => {
      select.replaceChildren();
      if (choices.length === 0) {
        const option = el("option", "", "No non-empty branches available");
        option.value = "";
        select.append(option);
        select.disabled = true;
        return;
      }
      for (const [name] of choices) {
        const option = el("option", "", branchDisplayName(name));
        option.value = name;
        option.title = name;
        select.append(option);
      }
      select.disabled = false;
      select.value = choices.some(([name]) => name === preferred)
        ? preferred
        : choices[0][0];
    };
    const preferredBefore = selectedBranch || previousBefore;
    fill(compareBefore, preferredBefore);
    const preferredAfter = choices.some(([name]) => name === previousAfter) &&
      previousAfter !== compareBefore.value
      ? previousAfter
      : choices.find(([name]) => name !== compareBefore.value)?.[0];
    fill(compareAfter, preferredAfter);
    clearHistoryDistance();
  }

  function updateComparisonButton() {
    const choices = [...branchHeads].filter(([, head]) => head !== null);
    const unavailable = choices.length < 2 ||
      compareBefore.value === compareAfter.value ||
      !branchHeads.get(compareBefore.value) ||
      !branchHeads.get(compareAfter.value);
    compareButton.disabled = unavailable;
    historyDistanceButton.disabled = unavailable || historyDistancePending;
    compareRecordsButton.disabled = unavailable || comparisonRequest !== null;
  }

  function appendComparisonRows() {
    const list = compareResults.querySelector(".comparison-list");
    const end = Math.min(comparisonOffset + 50, comparisonRows.length);
    for (; comparisonOffset < end; comparisonOffset += 1) {
      const change = comparisonRows[comparisonOffset];
      const kind = change.before === null ? "Added" : change.after === null ? "Removed" : "Modified";
      const row = el("article", "comparison-row " + kind.toLowerCase());
      const heading = el("div", "revision-heading");
      heading.append(el("strong", "", `${kind} record`));
      heading.append(el("span", "change-marker", kind === "Added" ? "+" : kind === "Removed" ? "−" : "↻"));
      row.append(heading);
      row.append(el("p", "change-description", kind === "Added"
        ? "A record exists in the selected revision but not in the base."
        : kind === "Removed"
          ? "A record exists in the base but not in the selected revision."
          : "The record content differs between these revisions."));
      const technical = el("details", "technical-change");
      technical.append(el("summary", "", "Show technical record details"));
      const values = el("div", "comparison-values");
      values.append(el("span", "muted", "Record address"));
      values.append(el("code", "full-id", change.element));
      values.append(el("span", "muted", "Before"));
      values.append(el("code", "full-id", change.before ?? "—"));
      values.append(el("span", "muted", "After"));
      values.append(el("code", "full-id", change.after ?? "—"));
      technical.append(values);
      row.append(technical);
      list.append(row);
    }
    const more = compareResults.querySelector(".compare-more");
    more.hidden = comparisonOffset >= comparisonRows.length;
  }

  function appendComparisonOverview(report) {
    const total = Math.max(report.changes, 1);
    const overview = el("section", "comparison-overview");
    overview.setAttribute("aria-label", "Change overview");
    for (const [label, value, kind] of [
      ["Added", report.added, "added"],
      ["Modified", report.modified, "modified"],
      ["Removed", report.removed, "removed"],
    ]) {
      const card = el("div", `change-total ${kind}`);
      card.append(el("strong", "change-total-value", String(value)));
      card.append(el("span", "change-total-label", `${label} records`));
      overview.append(card);
    }
    const bar = el("div", "change-bar");
    bar.setAttribute("role", "img");
    bar.setAttribute("aria-label", `${report.added} added, ${report.modified} modified, ${report.removed} removed records`);
    for (const [value, kind, label] of [
      [report.added, "added", "Added"],
      [report.modified, "modified", "Modified"],
      [report.removed, "removed", "Removed"],
    ]) {
      if (value === 0) continue;
      const segment = el("span", `change-bar-segment ${kind}`);
      segment.style.width = `${(value / total) * 100}%`;
      segment.setAttribute("aria-hidden", "true");
      segment.title = `${value} ${label.toLowerCase()}`;
      bar.append(segment);
    }
    overview.append(bar);
    overview.append(el("p", "change-disclaimer", "Counts refer to stored records. They do not identify BIM elements or prove semantic validity."));
    compareResults.append(overview);
  }

  function selectedComparison(action) {
    const beforeBranch = compareBefore.value;
    const afterBranch = compareAfter.value;
    const before = branchHeads.get(beforeBranch);
    const after = branchHeads.get(afterBranch);
    if (!before || !after || beforeBranch === afterBranch) return;
    action(before, after, branchDisplayName(beforeBranch), branchDisplayName(afterBranch));
  }

  async function compareRevisions(before, after, beforeLabel, afterLabel) {
    const request = startComparison();
    compareResults.hidden = false;
    compareResults.replaceChildren(el("p", "muted", "Comparing selected revisions…"));
    try {
      const query = new URLSearchParams({ before, after });
      const data = await api(`/api/compare?${query}`, { signal: request.signal });
      if (request.signal.aborted) return;
      compareResults.replaceChildren();
      compareResults.append(el("p", "comparison-title", beforeLabel + " → " + afterLabel));
      const endpoints = el("details", "technical-change");
      endpoints.append(el("summary", "", "Show exact revisions compared"));
      const ids = el("div", "comparison-endpoints");
      ids.append(el("span", "muted", "Before revision"));
      ids.append(el("code", "full-id", before));
      ids.append(el("span", "muted", "After revision"));
      ids.append(el("code", "full-id", after));
      endpoints.append(ids);
      compareResults.append(endpoints);
      const report = data.report;
      appendComparisonOverview(report);
      if (data.changes.length === 0) {
        compareResults.append(el("p", "empty", "The revisions contain identical record keys and values."));
        status.textContent = "Comparison complete. No semantic validation was performed.";
        status.classList.remove("error");
        return;
      }
      comparisonRows = data.changes;
      comparisonOffset = 0;
      const list = el("div", "comparison-list");
      compareResults.append(list);
      const more = el("button", "older compare-more", "Show more changes");
      more.type = "button";
      more.addEventListener("click", appendComparisonRows);
      compareResults.append(more);
      appendComparisonRows();
      status.textContent = "Comparison complete. These are raw record changes, not BIM validation.";
      status.classList.remove("error");
    } catch (error) {
      if (request.signal.aborted) return;
      compareResults.replaceChildren(el("p", "error", error.message));
      status.textContent = "Unable to compare the selected revisions.";
      status.classList.add("error");
    } finally {
      finishComparison(request);
    }
  }

  async function loadReferenceEvents(after = null) {
    const request = ++referenceEventsRequest;
    const query = new URLSearchParams({ limit: "30" });
    if (after) query.set("after", after);
    referenceEventsMore.hidden = true;
    if (!after) referenceEventList.replaceChildren(el("p", "empty", "Loading rebase history…"));
    try {
      const page = await api(`/api/reference-events?${query}`);
      if (request !== referenceEventsRequest) return;
      if (!after) referenceEventList.replaceChildren();
      for (const event of page.events) {
        const row = el("article", "revision");
        const branch = branchDisplayName(event.source);
        row.append(el("h3", "revision-heading revision-message", branch));
        const actions = el("div", "revision-actions");
        const before = event.expected_source.revision;
        const after = event.replacement_source.revision;
        for (const [revision, phase] of [[before, "Before rebase"], [after, "After rebase"]]) {
          if (!revision) continue;
          const view = el("button", "inline-action", phase);
          view.type = "button";
          view.addEventListener("click", () => openModel(revision, phase, branch, "code"));
          actions.append(view);
        }
        if (before && after && before !== after) {
          const compare = el("button", "inline-action", "Compare revisions");
          compare.type = "button";
          compare.addEventListener("click", () => {
            if (pngFile) compareImages(before, after, "Before rebase", "After rebase");
            else if (documentFile) compareText(before, after, "Before rebase", "After rebase");
            else openVisualComparison(before, after, "Before rebase", "After rebase", "code");
          });
          actions.append(compare);
        }
        row.append(actions);
        const details = el("details", "revision-technical");
        details.append(el("summary", "", "Event details"));
        details.append(el("code", "full-id", event.event));
        row.append(details);
        referenceEventList.append(row);
      }
      if (!after && page.events.length === 0) {
        referenceEventList.append(el("p", "empty", "This replica has no retained rebase events."));
      }
      referenceEventsLoaded = true;
      nextReferenceEvent = page.next;
      referenceEventsMore.hidden = nextReferenceEvent === null;
    } catch (error) {
      if (request !== referenceEventsRequest) return;
      referenceEventsLoaded = false;
      referenceEventList.replaceChildren(el("p", "error", `Unable to read rebase history: ${error.message}`));
    }
  }

  async function loadHistory(offset, replace) {
    const request = ++historyRequest;
    const head = branchHeads.get(selectedBranch);
    try {
      const query = new URLSearchParams({ branch: selectedBranch, offset: String(offset), limit: "30" });
      const data = await api(`/api/history?${query}`);
      if (request !== historyRequest) return;
      if (replace) historyList.replaceChildren();
      document.querySelector("#history-count").textContent = `${data.total_revisions} revisions`;
      for (const revision of data.revisions) {
        const card = el("details", "revision");
        const heading = el("span", "revision-heading");
        heading.append(el("strong", "revision-message", revision.message || "Saved revision"));
        heading.append(el("span", "parent-count", `${revision.parents.length} parent${revision.parents.length === 1 ? "" : "s"}`));
        const summary = el("summary", "revision-summary");
        summary.append(heading);
        card.append(summary);
        const actions = el("div", "revision-actions");
        const fileKind = pngFile ? "image" : documentFile ? "document" : "model";
        const open = el("button", "inline-action", `View ${fileKind} at this revision`);
        open.type = "button";
        open.addEventListener("click", () => openModel(revision.revision, revision.message, branchDisplayName(selectedBranch), "code"));
        actions.append(open);
        if (revision.parents.length > 0) {
          const multipleParents = revision.parents.length > 1;
          const predecessor = multipleParents ? "parent" : "previous revision";
          const action = pngFile ? `Compare image with ${predecessor}`
            : documentFile ? `Compare text with ${predecessor}`
            : `Compare with ${predecessor} in 3D`;
          const compare = el("button", "inline-action", action);
          const parentSelect = el("select");
          if (multipleParents) {
            parentSelect.setAttribute("aria-label", "Parent revision to compare");
            revision.parents.forEach((parent, index) => {
              const option = el("option", "", `Parent ${index + 1} · ${parent.slice(0, 12)}`);
              option.value = String(index);
              parentSelect.append(option);
            });
            actions.append(parentSelect);
          }
          compare.type = "button";
          compare.addEventListener("click", () => {
            const parentIndex = multipleParents ? Number(parentSelect.value) : 0;
            const parent = revision.parents[parentIndex];
            const parentLabel = multipleParents ? `Parent ${parentIndex + 1}` : "Previous revision";
            if (pngFile) compareImages(parent, revision.revision, parentLabel, "Selected revision");
            else if (documentFile) compareText(parent, revision.revision, parentLabel, "Selected revision");
            else openVisualComparison(parent, revision.revision, parentLabel, "Selected revision", "code");
          });
          actions.append(compare);
        }
        card.append(actions);
        const technical = el("details", "revision-technical");
        technical.append(el("summary", "", "Show technical revision details"));
        const meta = el("div", "revision-meta");
        meta.append(el("span", "", "Transaction"));
        meta.append(el("code", "full-id", revision.transaction));
        meta.append(el("span", "", "Revision"));
        meta.append(el("code", "full-id", revision.revision));
        const copyRevision = el("button", "copy-id", "Copy revision ID");
        copyRevision.type = "button";
        copyRevision.setAttribute("aria-label", `Copy revision ${revision.revision}`);
        copyRevision.addEventListener("click", async () => {
          try {
            await navigator.clipboard.writeText(revision.revision);
            status.textContent = "Revision ID copied to clipboard.";
            status.classList.remove("error");
          } catch {
            status.textContent = "Clipboard access is unavailable. Select the full revision ID to copy it.";
          }
        });
        meta.append(copyRevision);
        if (revision.root) {
          meta.append(el("span", "", "Model root"));
          meta.append(el("code", "full-id", revision.root));
        }
        technical.append(meta);
        if (revision.parents.length > 0) {
          const parents = el("div", "revision-parents");
          parents.append(el("span", "", "Parent revisions"));
          for (const parent of revision.parents) parents.append(el("code", "full-id", parent));
          technical.append(parents);
        }
        card.append(technical);
        historyList.append(card);
      }
      if (replace && data.revisions.length === 0) historyList.append(el("p", "empty", "This branch has no revisions."));
      loadedHistoryHead = head;
      nextOffset = data.next_offset;
      olderButton.hidden = nextOffset === null;
      status.textContent = "Connected. Repository data stays on this computer.";
      status.classList.remove("error");
    } catch (error) {
      if (request === historyRequest) showError(error);
    }
  }

  function reviewBasePicker(input, endpoints, locked) {
    const picker = el("div", "review-base-picker");
    const find = el("button", "inline-action", "Find common bases");
    find.type = "button";
    const results = el("div", "review-base-results");
    const message = el("p", "muted");
    message.setAttribute("role", "status");
    picker.append(find, message, results);
    let request = 0;
    const matches = (left, right) => {
      const current = endpoints();
      return picker.isConnected && !locked() && left === current.left && right === current.right;
    };
    const reset = () => {
      request += 1;
      find.disabled = false;
      message.textContent = "";
      results.replaceChildren();
    };
    async function load(left, right, after = null) {
      const attempt = ++request;
      find.disabled = true;
      message.textContent = "Finding common bases…";
      try {
        const query = new URLSearchParams({ left, right });
        if (after) query.set("after", after);
        const page = await api(`/api/merge-bases?${query}`);
        if (attempt !== request || !matches(left, right)) return;
        message.textContent = page.total_bases === 0
          ? "These revisions have no common ancestor."
          : page.total_bases === 1 ? "One common base." : `${page.total_bases} common bases. Choose a revision.`;
        results.querySelector("[data-more-bases]")?.remove();
        for (const id of page.bases) {
          const choice = el("button", "inline-action full-id", id);
          choice.type = "button";
          choice.addEventListener("click", () => {
            if (!matches(left, right)) return;
            input.value = id;
            message.textContent = `Selected merge base ${id.slice(0, 12)}.`;
          });
          results.append(choice);
        }
        if (page.next_after) {
          const more = el("button", "inline-action", "Load more bases");
          more.type = "button";
          more.dataset.moreBases = "";
          more.addEventListener("click", async () => {
            if (!matches(left, right)) return;
            more.disabled = true;
            await load(left, right, page.next_after);
            more.disabled = false;
          });
          results.append(more);
        }
      } catch (error) {
        if (attempt === request && matches(left, right)) message.textContent = error.message;
      } finally {
        if (attempt === request) find.disabled = false;
      }
    }
    find.addEventListener("click", () => {
      if (locked()) return;
      reset();
      const { left, right } = endpoints();
      if (left && right) load(left, right);
      else message.textContent = "Select two branches with saved revisions.";
    });
    return { element: picker, reset };
  }

  const reviewDraftBase = document.querySelector("#review-base");
  const reviewDraftEndpoints = () => ({
    left: branchHeads.get(document.querySelector("#review-source").value),
    right: branchHeads.get(document.querySelector("#review-destination").value),
  });
  const reviewDraftPicker = reviewBasePicker(reviewDraftBase, reviewDraftEndpoints, () => Boolean(pendingReview));
  let lastDraftEndpoints;
  function refreshReviewDraftBases() {
    const current = reviewDraftEndpoints();
    if (!pendingReview && (lastDraftEndpoints?.left !== current.left || lastDraftEndpoints?.right !== current.right)) {
      reviewDraftBase.value = "";
      reviewDraftPicker.reset();
    }
    lastDraftEndpoints = current;
  }
  reviewDraftBase.after(reviewDraftPicker.element);
  for (const id of ["review-source", "review-destination"]) {
    document.getElementById(id).addEventListener("change", refreshReviewDraftBases);
  }

  function updateReviewBranches() {
    const source = document.querySelector("#review-source");
    const destination = document.querySelector("#review-destination");
    const saved = [...branchHeads].filter(([, head]) => head);
    const previous = [source.value, destination.value];
    for (const [index, select] of [source, destination].entries()) {
      select.replaceChildren();
      for (const [branch, head] of saved) {
        const option = el("option", "", `${branchDisplayName(branch)} · ${head.slice(0, 12)}`);
        option.value = branch;
        select.append(option);
      }
      select.value = saved.some(([name]) => name === previous[index])
        ? previous[index] : saved[index]?.[0] ?? "";
    }
    refreshReviewDraftBases();
    document.querySelector("#review-new").hidden = !canOpenReviews || saved.length < 2;
  }

  async function createLocalReview(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const submit = document.querySelector("#review-submit");
    const title = document.querySelector("#review-title").value.trim();
    const source_branch = document.querySelector("#review-source").value;
    const destination_branch = document.querySelector("#review-destination").value;
    const base = document.querySelector("#review-base").value || null;
    const source = branchHeads.get(source_branch);
    const destination = branchHeads.get(destination_branch);
    if (!canOpenReviews || submit.disabled) return;
    if (!title || !source || !destination || source_branch === destination_branch) {
      showError(new Error("Enter a title and select two different branches with saved revisions."));
      return;
    }
    const selection = { title, source_branch, destination_branch, base };
    if (pendingReview && Object.keys(selection).some(key => selection[key] !== pendingReview[key])) {
      showError(new Error("Retry the unchanged proposal after an uncertain reply."));
      return;
    }
    try {
      pendingReview ??= { ...selection, source, destination, transaction: newTransactionId() };
      submit.disabled = true;
      const reply = await api("/api/review-open", { method: "POST", body: JSON.stringify(pendingReview) });
      pendingReview = null;
      form.reset();
      reviewDraftPicker.reset();
      form.hidden = true;
      await loadReviews();
      await openReview({ review: reply.review, title, status: "open" });
    } catch (error) {
      if (error.status && error.status < 500) pendingReview = null;
      showError(error);
    } finally {
      submit.disabled = false;
    }
  }

  async function loadReviews(after = null, append = false) {
    const container = document.querySelector("#reviews");
    if (!append) {
      container.replaceChildren();
      nextReviewAfter = null;
    }
    updateReviewBranches();
    document.querySelector("#review-list-view").hidden = false;
    document.querySelector("#review-detail").hidden = true;
    try {
      const query = new URLSearchParams({ limit: "50" });
      if (after) query.set("after", after);
      const data = await api(`/api/reviews?${query}`);
      if (!append && data.reviews.length === 0) {
        container.append(el("p", "empty", "There are no local review proposals."));
      }
      for (const review of data.reviews) {
        const card = el("article", "review-card");
        const open = el("button", "review-open");
        open.type = "button";
        const top = el("span", "revision-heading");
        top.append(el("strong", "", review.title));
        top.append(el("span", "status-pill", review.status));
        open.append(top);
        open.addEventListener("click", () => openReview(review));
        card.append(open);
        card.append(el("p", "muted", `${review.source_branch} → ${review.destination_branch}`));
        card.append(el("code", "full-id", review.review));
        container.append(card);
      }
      nextReviewAfter = data.next_after;
      document.querySelector("#reviews-older").hidden = nextReviewAfter === null;
      status.textContent = "Connected to the local review history.";
      status.classList.remove("error");
    } catch (error) {
      container.append(el("p", "error", error.message));
      document.querySelector("#reviews-older").hidden = nextReviewAfter === null;
    }
  }

  async function openReview(review) {
    if (selectedReview !== review.review) {
      document.querySelector("#comment-text").value = pendingComments.get(review.review)?.text ?? "";
      document.querySelector("#comment-anchor").value = "";
      document.querySelector("#review-close-reason").value = pendingClosures.get(review.review)?.reason ?? "";
      toggleReviewClose(false);
    }
    selectedReview = review.review;
    selectedReviewHead = null;
    nextReviewEvent = null;
    document.querySelector("#review-list-view").hidden = true;
    document.querySelector("#review-detail").hidden = false;
    document.querySelector("#review-detail-title").textContent = review.title;
    const statusPill = document.querySelector("#review-status");
    statusPill.textContent = review.status;
    statusPill.className = `status-pill status-${review.status}`;
    document.querySelector("#review-proposal").replaceChildren();
    document.querySelector("#review-events").replaceChildren();
    document.querySelector("#comment-form").hidden = true;
    document.querySelector("#review-older").hidden = true;
    document.querySelector("#review-close-toggle").hidden = true;
    await loadReviewEvents(null, true);
  }

  function renderReviewProposal(page) {
    const proposal = document.querySelector("#review-proposal");
    proposal.replaceChildren();
    proposal.append(el("p", "eyebrow", "PROPOSED CHANGE"));
    proposal.append(el("p", "proposal-branches", `${page.proposal.source_branch} → ${page.proposal.destination_branch}`));
    const actions = el("div", "proposal-actions");
    const format = pngFile ? "images" : documentFile ? "text" : "3D";
    const addComparison = (title, before, after, beforeLabel, afterLabel) => {
      const button = el("button", "inline-action", `${title} · ${format}`);
      button.type = "button";
      button.addEventListener("click", () => {
        if (pngFile) compareImages(before, after, beforeLabel, afterLabel);
        else if (documentFile) compareText(before, after, beforeLabel, afterLabel);
        else openVisualComparison(before, after, beforeLabel, afterLabel, "reviews");
      });
      actions.append(button);
    };
    addComparison("Compare proposed changes", page.proposal.base, page.proposal.source, "Merge base", "Proposed source");
    if (page.proposal.candidate) {
      addComparison("Compare recorded candidate", page.proposal.destination, page.proposal.candidate, "Proposed destination", "Recorded candidate");
    }
    for (const [linked, label] of [[page.replaces, "Open previous review"], [page.replacement, "Open replacement review"]]) {
      if (!linked) continue;
      const button = el("button", "inline-action", label);
      button.type = "button";
      button.addEventListener("click", () => openReview({ review: linked.review, title: label, status: "" }));
      actions.append(button);
    }
    proposal.append(actions);
    const fields = [
      ["Proposed source revision", page.proposal.source],
      ["Proposed destination revision", page.proposal.destination],
      ["Merge base", page.proposal.base],
      ["Current source branch head", page.observed_source],
      ["Current destination branch head", page.observed_destination],
    ];
    if (page.proposal.candidate) fields.push(["Recorded candidate", page.proposal.candidate]);
    for (const [label, value] of fields) {
      proposal.append(el("span", "muted", label));
      proposal.append(el("code", "full-id", value ?? "No current branch head"));
    }
    proposal.append(el("span", "muted", "Current branch heads match proposal"));
    proposal.append(el("strong", "", page.heads_match_proposal ? "Yes" : "No"));
    renderReviewReplacement(page, proposal);
  }

  function renderReviewReplacement(page, container) {
    const review = selectedReview;
    const pending = pendingReplacements.get(review);
    const changed = page.observed_source && page.observed_destination && !page.heads_match_proposal;
    if (!canOpenReviews || (!pending && (page.status !== "open" || !changed))) return;
    const control = el("details", "review-replacement");
    control.append(el("summary", "inline-action", pending ? "Retry replacement" : "Replace proposal"));
    const form = el("form", "comment-form");
    const reasonLabel = el("label", "", "Reason for replacing this proposal");
    reasonLabel.htmlFor = "review-replace-reason";
    const reason = el("textarea");
    reason.id = reasonLabel.htmlFor;
    reason.rows = 3;
    reason.maxLength = 1024;
    reason.required = true;
    reason.value = pending?.reason ?? "";
    reason.readOnly = Boolean(pending);
    const baseLabel = el("label", "", "Merge base revision (optional)");
    baseLabel.htmlFor = "review-replace-base";
    const base = el("input");
    base.id = baseLabel.htmlFor;
    base.pattern = "[0-9a-f]{64}";
    base.value = pending?.proposal.base ?? "";
    base.readOnly = Boolean(pending);
    const submit = el("button", "older", "Confirm replacement");
    submit.type = "submit";
    form.append(el("p", "muted", pending
      ? "Retry the same revisions and reason. The previous request may already have succeeded."
      : "Open a proposal at the displayed branch heads and keep this discussion in the superseded review."),
    reasonLabel, reason, baseLabel, base, submit);
    if (!pending) {
      const picker = reviewBasePicker(base, () => ({
        left: page.observed_source, right: page.observed_destination,
      }), () => pendingReplacements.has(review));
      base.after(picker.element);
    }
    control.append(form);
    container.append(control);
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (submit.disabled || !reason.value.trim()) return;
      submit.disabled = true;
      try {
        let request = pendingReplacements.get(review);
        if (!request) {
          request = {
            review, expected_head: page.head, replacement: newTransactionId(), reason: reason.value.trim(),
            proposal: {
              transaction: newTransactionId(),
              title: page.proposal.title,
              source_branch: page.proposal.source_branch,
              source: page.observed_source,
              destination_branch: page.proposal.destination_branch,
              destination: page.observed_destination,
              base: base.value || null,
            },
          };
          pendingReplacements.set(review, request);
          reason.readOnly = true;
          base.readOnly = true;
        }
        const result = await api("/api/review-replace", { method: "POST", body: JSON.stringify(request) });
        pendingReplacements.delete(review);
        if (selectedReview === review) await openReview({ review: result.replacement_review, title: page.proposal.title, status: "open" });
      } catch (error) {
        if (error.status && error.status < 500) {
          pendingReplacements.delete(review);
          reason.readOnly = false;
          base.readOnly = false;
        }
        if (selectedReview === review) {
          if (error.status === 409) await loadReviewEvents(null, true);
          showError(error);
        }
      } finally {
        submit.disabled = false;
      }
    });
  }

  function setCommentAnchors(proposal) {
    const select = document.querySelector("#comment-anchor");
    const previous = select.value;
    const entries = new Map();
    for (const [label, revision] of [
      ["Proposed source", proposal.source],
      ["Proposed destination", proposal.destination],
      ["Merge base", proposal.base],
      ["Recorded candidate", proposal.candidate],
    ]) {
      if (!revision) continue;
      const labelList = entries.get(revision) ?? [];
      labelList.push(label);
      entries.set(revision, labelList);
    }
    const project = el("option", "", "Whole project");
    project.value = "";
    select.replaceChildren(project);
    for (const [revision, labels] of entries) {
      const option = el("option", "", `${labels.join(" / ")} · ${revision.slice(0, 12)}`);
      option.value = revision;
      select.append(option);
    }
    select.value = entries.has(previous) ? previous : "";
  }

  function reviewEventAnchor(event) {
    return event.kind === "comment_attachment" ? event.data?.packet?.request?.input?.anchor : event.data?.anchor;
  }

  function eventSummary(item) {
    const kind = item.event.kind;
    const data = item.event.data ?? {};
    if (kind === "open") return { title: "Review opened", text: data.title ?? "Proposal recorded" };
    if (kind === "open_replacement") return { title: "Replacement review opened", text: data.proposal?.title ?? "Proposal recorded" };
    if (kind === "comment") return { title: "Unattributed comment", text: data.text ?? "" };
    if (kind === "signed_comment") return { title: "Signed comment", text: data.text ?? "" };
    if (kind === "close") return { title: "Review closed", text: data.reason ?? "" };
    if (kind === "supersede") return { title: "Review superseded", text: data.reason ?? "" };
    if (kind === "import_attribution") return { title: "Comment import recorded", text: "Import attribution retained in this event." };
    if (kind === "comment_attachment") return {
      title: "Attached signed comment",
      text: data.packet?.request?.input?.text ?? "",
    };
    return { title: "Review event", text: "An event was retained." };
  }

  function reviewEventDetails(item) {
    const { kind } = item.event;
    const data = item.event.data ?? {};
    const fields = [["Event revision", item.revision]];
    if (kind === "signed_comment") {
      fields.push(["Authority domain", data.domain], ["Author action", data.action],
        ["Signed content", data.signed_content], ["Applied policy", data.applied_policy]);
    } else if (kind === "import_attribution") {
      fields.push(["Source comment", data.source_revision], ["Author action", data.source_action],
        ["Importer action", data.importer_action], ["Applied policy", data.applied_policy]);
    } else if (kind === "comment_attachment") {
      const author = data.packet?.request?.action?.body;
      fields.push(["Source comment", data.packet?.revision], ["Original author", author?.actor?.id],
        ["Author action", author?.id], ["Signing policy", author?.policy],
        ["Importer action", data.importer_action], ["Attachment policy", data.applied_policy]);
    }
    const anchor = reviewEventAnchor(item.event);
    if (anchor?.element) fields.push(["Anchored record", anchor.element]);
    const details = el("details", "technical-change");
    details.append(el("summary", "", "Event details"));
    const list = el("dl");
    for (const [label, value] of fields) {
      if (typeof value !== "string") continue;
      const description = el("dd");
      description.append(el("code", "full-id", value));
      list.append(el("dt", "", label), description);
    }
    details.append(list);
    return details;
  }

  async function loadReviewEvents(start, replace) {
    const events = document.querySelector("#review-events");
    const reviewId = selectedReview;
    try {
      const query = new URLSearchParams({ review: reviewId, limit: "30" });
      if (start) query.set("start", start);
      const page = await api(`/api/review-history?${query}`);
      if (reviewId !== selectedReview) return;
      if (replace) events.replaceChildren();
      if (replace) {
        selectedReviewHead = page.head;
        document.querySelector("#review-detail-title").textContent = page.proposal.title;
        const statusPill = document.querySelector("#review-status");
        statusPill.textContent = page.status;
        statusPill.className = `status-pill status-${page.status}`;
        renderReviewProposal(page);
        setCommentAnchors(page.proposal);
        const pending = pendingComments.get(reviewId);
        if (pending) document.querySelector("#comment-anchor").value = pending.anchor.revision ?? "";
        document.querySelector("#comment-form").hidden = !canWriteComments || page.status !== "open";
        const closure = pendingClosures.get(reviewId);
        const close = document.querySelector("#review-close-toggle");
        close.hidden = !canOpenReviews || (page.status !== "open" && !closure);
        close.textContent = closure ? "Retry closure" : "Close review";
        if (close.hidden) toggleReviewClose(false);
      }
      for (const item of page.events) {
        const card = el("article", "review-event");
        const summary = eventSummary(item);
        const heading = el("div", "revision-heading");
        heading.append(el("strong", "", summary.title));
        card.append(heading);
        if (summary.text) {
          const text = el("p", "event-text", summary.text);
          text.setAttribute("dir", "auto");
          card.append(text);
        }
        const anchor = reviewEventAnchor(item.event);
        if (anchor) {
          const label = anchor.kind === "property" ? `${anchor.kind}: ${anchor.path}` : anchor.kind;
          card.append(el("p", "event-anchor", `Anchor: ${label}`));
          if (/^[0-9a-f]{64}$/.test(anchor.revision ?? "")) {
            const recordAnchor = anchor.kind === "element" || anchor.kind === "property";
            const open = el("button", "inline-action",
              recordAnchor ? "Open revision containing the anchored record" : "Open anchored revision");
            open.type = "button";
            open.addEventListener("click", () => openModel(anchor.revision, "", "Review anchor", "reviews"));
            card.append(open);
          }
        }
        card.append(reviewEventDetails(item));
        events.append(card);
      }
      if (replace && page.events.length === 0) events.append(el("p", "empty", "This review has no retained events."));
      nextReviewEvent = page.next;
      document.querySelector("#review-older").hidden = nextReviewEvent === null;
      status.textContent = "Connected to the local review history.";
      status.classList.remove("error");
    } catch (error) {
      if (reviewId !== selectedReview) return;
      if (replace) events.replaceChildren();
      events.append(el("p", "error", error.message));
      document.querySelector("#review-older").hidden = true;
    }
  }

  function newTransactionId() {
    const bytes = new Uint8Array(16);
    window.crypto.getRandomValues(bytes);
    return [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  }

  function toggleReviewClose(visible) {
    document.querySelector("#review-close-form").hidden = !visible;
    document.querySelector("#review-close-toggle").setAttribute("aria-expanded", String(visible));
  }

  async function closeLocalReview(event) {
    event.preventDefault();
    const submit = document.querySelector("#review-close-submit");
    const reasonField = document.querySelector("#review-close-reason");
    const reason = reasonField.value.trim();
    const review = selectedReview;
    if (!canOpenReviews || !review || !selectedReviewHead || !reason || submit.disabled) return;
    let request = pendingClosures.get(review);
    if (request && request.reason !== reason) {
      showError(new Error("Retry with the same reason after an uncertain reply."));
      return;
    }
    try {
      if (!request) {
        request = { review, expected_head: selectedReviewHead, transaction: newTransactionId(), reason };
        pendingClosures.set(review, request);
      }
      submit.disabled = true;
      await api("/api/review-close", { method: "POST", body: JSON.stringify(request) });
      pendingClosures.delete(review);
      if (selectedReview !== review) return;
      reasonField.value = "";
      toggleReviewClose(false);
      await loadReviewEvents(null, true);
    } catch (error) {
      if (error.status && error.status < 500) pendingClosures.delete(review);
      if (selectedReview !== review) return;
      if (error.status === 409) await loadReviewEvents(null, true);
      showError(error);
    } finally {
      submit.disabled = false;
    }
  }

  async function addLocalComment(event) {
    event.preventDefault();
    const submit = document.querySelector("#comment-submit");
    const textField = document.querySelector("#comment-text");
    const select = document.querySelector("#comment-anchor");
    const text = textField.value;
    const revision = select.value;
    if (!canWriteComments || !selectedReview || !selectedReviewHead || !text.trim() || submit.disabled) return;
    let pendingComment = pendingComments.get(selectedReview);
    if (pendingComment && (pendingComment.text !== text || (pendingComment.anchor.revision ?? "") !== revision)) {
      status.textContent = "Retry with the same comment and anchor after an uncertain reply.";
      status.classList.add("error");
      return;
    }
    if (!pendingComment) {
      try {
        pendingComment = {
          review: selectedReview,
          expected_head: selectedReviewHead,
          transaction: newTransactionId(),
          anchor: revision ? { kind: "revision", revision } : { kind: "project" },
          text,
        };
        pendingComments.set(selectedReview, pendingComment);
      } catch {
        status.textContent = "Secure random IDs are unavailable; this browser cannot add a comment.";
        status.classList.add("error");
        return;
      }
    }
    const request = pendingComment;
    submit.disabled = true;
    try {
      await api("/api/review-comment", {
        method: "POST",
        body: JSON.stringify(request),
      });
      pendingComments.delete(request.review);
      if (selectedReview !== request.review) return;
      textField.value = "";
      status.textContent = "Comment added to the local review without verified user attribution.";
      status.classList.remove("error");
      await loadReviewEvents(null, true);
    } catch (error) {
      if (error.status && error.status < 500) pendingComments.delete(request.review);
      if (selectedReview !== request.review) return;
      status.textContent = `Unable to add local comment: ${error.message}`;
      status.classList.add("error");
    } finally {
      submit.disabled = false;
    }
  }

  document.querySelector("#refresh").addEventListener("click", () => {
    loadBranches().catch(showError);
    if (!referenceEvents.hidden && referenceEvents.open) loadReferenceEvents();
    else referenceEventsLoaded = false;
  });
  referenceEvents.addEventListener("toggle", () => {
    if (referenceEvents.open && !referenceEventsLoaded) loadReferenceEvents();
  });
  referenceEventsMore.addEventListener("click", () => {
    if (nextReferenceEvent !== null) loadReferenceEvents(nextReferenceEvent);
  });
  document.querySelector("#comment-form").addEventListener("submit", addLocalComment);
  document.querySelector("#review-new").addEventListener("click", () => {
    updateReviewBranches();
    const form = document.querySelector("#review-create");
    form.hidden = !form.hidden;
    if (!form.hidden) document.querySelector("#review-title").focus();
  });
  document.querySelector("#review-create").addEventListener("submit", createLocalReview);
  document.querySelector("#review-close-toggle").addEventListener("click", () => {
    const visible = document.querySelector("#review-close-form").hidden;
    toggleReviewClose(visible);
    if (visible) document.querySelector("#review-close-reason").focus();
  });
  document.querySelector("#review-close-form").addEventListener("submit", closeLocalReview);
  branchFilter.addEventListener("input", applyBranchFilter);
  compareBefore.addEventListener("change", clearHistoryDistance);
  compareAfter.addEventListener("change", clearHistoryDistance);
  historyDistanceButton.addEventListener("click", showHistoryDistance);
  compareButton.addEventListener("click", () => selectedComparison(pngFile ? compareImages : documentFile ? compareText : openVisualComparison));
  compareRecordsButton.addEventListener("click", () => selectedComparison(compareRevisions));
  document.querySelector("#model-diff-records").addEventListener("click", () => {
    if (!visualComparison) return;
    const { before, after, beforeLabel, afterLabel } = visualComparison;
    switchPanel("changes");
    compareRevisions(before, after, beforeLabel, afterLabel);
  });
  document.querySelector("#model-diff-base").addEventListener("click", () => {
    const comparison = visualComparison;
    if (!comparison) return;
    openModel(comparison.before, "Base revision", comparison.beforeLabel, comparison.returnPanel);
  });
  document.querySelector("#model-diff-target").addEventListener("click", () => {
    const comparison = visualComparison;
    if (!comparison) return;
    openModel(comparison.after, "Target revision", comparison.afterLabel, comparison.returnPanel);
  });
  contentsBranch.addEventListener("change", () => selectBranch(contentsBranch.value));
  contentsModel.addEventListener("click", () => openModel(branchHeads.get(selectedBranch), latestMessage));
  olderButton.addEventListener("click", () => {
    if (nextOffset !== null) loadHistory(nextOffset, false);
  });
  document.querySelector("#branches-older").addEventListener("click", () => {
    if (nextBranchAfter !== null) loadBranches(nextBranchAfter, true).catch(showError);
  });
  document.querySelector("#contents-older").addEventListener("click", () => {
    if (nextBranchAfter !== null) loadBranches(nextBranchAfter, true).catch(showError);
  });
  document.querySelector("#reviews-back").addEventListener("click", () => {
    document.querySelector("#review-detail").hidden = true;
    document.querySelector("#review-list-view").hidden = false;
  });
  document.querySelector("#review-older").addEventListener("click", () => {
    if (nextReviewEvent !== null) loadReviewEvents(nextReviewEvent, false);
  });
  document.querySelector("#reviews-older").addEventListener("click", () => {
    if (nextReviewAfter !== null) loadReviews(nextReviewAfter, true);
  });
  for (const tab of document.querySelectorAll(".tab")) {
    tab.addEventListener("click", () => switchPanel(tab.dataset.panel));
  }
  for (const button of document.querySelectorAll("[data-open-panel]")) {
    button.addEventListener("click", () => switchPanel(button.dataset.openPanel));
  }

  if (!/^[0-9a-f]{64}$/.test(token)) {
    status.textContent = "This page needs the private session link printed by bimv web. Close it and reopen that link.";
    status.classList.add("error");
    return;
  }
  document.querySelector("#profile-link").href = `/profile#${token}`;
  loadBranches().catch(showError);
})();
