import { autoScrollSpeed, dropIndexForY, isPointInRect } from "./performances.ts";

// Pointer-based drag-to-reorder and cross-list drag-to-insert for vertically scrollable lists,
// with live placeholders, FLIP transitions, and continuous auto-scrolling near edges.

export interface DragReorderOptions {
  /** Direct-child selector for draggable rows inside the container */
  itemSelector: string;
  /** Dedicated grip handle inside each row (allows touch dragging and dragging even if it is a <button>) */
  handleSelector: string;
  /** Interactive controls inside a row that should never initiate a drag */
  ignoreSelector?: string;
  /** Called whenever the live placeholder order changes while dragging */
  onLiveOrderChange?: (rows: HTMLElement[], ghost: HTMLElement, targetIndex: number) => void;
  /** Called when a drag drops at a different index */
  onReorder: (fromIndex: number, toIndex: number) => void;
  /** Called when a drag is cancelled after it had already moved rows in the DOM */
  onCancel?: () => void;
  /** Called when an active drag starts or finishes (lets background renders wait until drop) */
  onDraggingChange?: (dragging: boolean) => void;
}

export interface DragInsertLocalSession {
  /** Called while the pointer is not over the primary target container; returns true when hovering an active local drop target */
  update: (pointerX: number, pointerY: number) => boolean;
  /** Scrollable container to auto-scroll while pointer is over it */
  scrollContainer: HTMLElement;
  /** Clear local visual drop state (e.g. when pointer enters the primary target container) */
  clear: () => void;
  /** Commit the current local drop target and clean up local visual state */
  commit: () => void;
  /** Cancel and restore any local DOM changes */
  cancel: () => void;
}

export interface DragInsertOptions<T> {
  /** Source containers holding draggable items */
  sourceContainers: HTMLElement[];
  /** Selector for draggable rows inside each source container */
  sourceItemSelector: string;
  /** Optional grip handle inside a source row (allows touch dragging even on scrollable lists) */
  sourceHandleSelector?: string;
  /** Interactive controls inside a source row that should never initiate a drag */
  ignoreSelector?: string;
  /** Direct-child selector for existing rows inside the target container */
  targetItemSelector: string;
  /** Extract the payload for a source row; return null to disallow dragging it */
  getPayload: (sourceRow: HTMLElement) => T | null;
  /** Create the placeholder element inserted into the target container while hovering over it */
  createPlaceholder: (payload: T, sourceRow: HTMLElement) => HTMLElement;
  /** Optional custom ghost element creator (defaults to cloning the source row) */
  createGhost?: (payload: T, sourceRow: HTMLElement) => HTMLElement;
  /** Optional local reorder/drop session inside the source container when not hovering targetContainer */
  createLocalSession?: (payload: T, sourceRow: HTMLElement, sourceContainer: HTMLElement) => DragInsertLocalSession | null;
  /** Called whenever the placeholder appears, moves, or disappears in the target list */
  onLiveTargetChange?: (targetRows: HTMLElement[], placeholder: HTMLElement | null, targetIndex: number | null) => void;
  /** Called when dropped inside the target container at `targetIndex` */
  onDrop: (payload: T, targetIndex: number) => void;
  /** Called when an active drag starts or finishes (lets background renders wait until drop/cancel) */
  onDraggingChange?: (dragging: boolean) => void;
}

interface ActiveDrag {
  pointerId: number;
  startX: number;
  startY: number;
  pointerY: number;
  row: HTMLElement;
  startIndex: number;
  currentIndex: number;
  started: boolean;
  grabOffsetY: number;
  dragHeight: number;
  ghost: HTMLElement | null;
  rafId: number;
  lastFrame: number;
  scrollRemainder: number;
}

interface ActiveInsertDrag<T> {
  pointerId: number;
  startX: number;
  startY: number;
  pointerX: number;
  pointerY: number;
  sourceContainer: HTMLElement;
  sourceRow: HTMLElement;
  payload: T;
  started: boolean;
  grabOffsetX: number;
  grabOffsetY: number;
  ghost: HTMLElement | null;
  placeholder: HTMLElement | null;
  localSession: DragInsertLocalSession | null;
  overTarget: boolean;
  overLocal: boolean;
  targetIndex: number | null;
  rafId: number;
  lastFrame: number;
  scrollRemainder: number;
}

const DRAG_THRESHOLD_PX = 4;

function canScrollInDirection(el: HTMLElement, speed: number): boolean {
  if (el.scrollHeight <= el.clientHeight + 1) return false;
  if (speed < 0) return el.scrollTop > 0;
  if (speed > 0) return el.scrollTop + el.clientHeight < el.scrollHeight - 0.5;
  return false;
}

export function rowVerticalCenters(container: HTMLElement, rows: readonly HTMLElement[], listRect: DOMRect): number[] {
  return rows.map((r) => {
    // Use transform-invariant offsetTop when container is the offsetParent so FLIP transitions never skew hit-testing
    if (r.offsetParent === container) {
      const top = listRect.top + container.clientTop + r.offsetTop - container.scrollTop;
      return top + r.offsetHeight / 2;
    }
    const rRect = r.getBoundingClientRect();
    return rRect.top + rRect.height / 2;
  });
}

export function captureTops(rows: readonly HTMLElement[]): Map<HTMLElement, number> | null {
  const reducedMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
  return reducedMotion ? null : new Map(rows.map((r) => [r, r.getBoundingClientRect().top]));
}

export function animateFlip(container: HTMLElement, rows: readonly HTMLElement[], beforeTop: Map<HTMLElement, number> | null): void {
  if (!beforeTop || rows.length === 0) return;
  for (const r of rows) {
    r.style.transition = "none";
    r.style.transform = "";
  }
  const shifted: HTMLElement[] = [];
  for (const r of rows) {
    const prev = beforeTop.get(r);
    if (prev === undefined) continue;
    const dy = prev - r.getBoundingClientRect().top;
    if (Math.abs(dy) >= 1) {
      r.style.transform = `translateY(${dy}px)`;
      shifted.push(r);
    }
  }
  if (shifted.length > 0) {
    void container.offsetHeight;
    for (const r of shifted) {
      r.style.transition = "transform 150ms cubic-bezier(0.2, 0, 0, 1)";
      r.style.transform = "";
    }
  }
}

function applyContainerAutoScroll(container: HTMLElement, pointerY: number, dt: number, state: { scrollRemainder: number }): boolean {
  const listRect = container.getBoundingClientRect();
  const speed = autoScrollSpeed(pointerY, listRect.top, listRect.bottom);
  if (speed !== 0 && canScrollInDirection(container, speed)) {
    const delta = speed * dt + state.scrollRemainder;
    const step = delta > 0 ? Math.floor(delta) : Math.ceil(delta);
    state.scrollRemainder = delta - step;
    if (step !== 0) {
      const before = container.scrollTop;
      container.scrollTop += step;
      return container.scrollTop !== before;
    }
    return false;
  }

  // On very short windows the parent panel itself may scroll when the list has hit its limit
  const panel = container.closest<HTMLElement>(".panel");
  if (panel && panel !== container) {
    const panelRect = panel.getBoundingClientRect();
    const panelSpeed = autoScrollSpeed(pointerY, panelRect.top, panelRect.bottom);
    if (panelSpeed !== 0 && canScrollInDirection(panel, panelSpeed)) {
      const delta = panelSpeed * dt + state.scrollRemainder;
      const step = delta > 0 ? Math.floor(delta) : Math.ceil(delta);
      state.scrollRemainder = delta - step;
      if (step !== 0) {
        const before = panel.scrollTop;
        panel.scrollTop += step;
        return panel.scrollTop !== before;
      }
    }
  }

  state.scrollRemainder = 0;
  return false;
}

function suppressNextClick(): void {
  const block = (ev: MouseEvent) => {
    ev.preventDefault();
    ev.stopPropagation();
  };
  window.addEventListener("click", block, { capture: true, once: true });
  setTimeout(() => window.removeEventListener("click", block, { capture: true }), 0);
}

export function setupDragReorder(container: HTMLElement, options: DragReorderOptions): void {
  const ignoreSelector = options.ignoreSelector ?? "button, a, input, select, textarea";
  let active: ActiveDrag | null = null;

  const getRows = (): HTMLElement[] =>
    Array.from(container.children).filter((child): child is HTMLElement => child instanceof HTMLElement && child.matches(options.itemSelector));

  const startDrag = (drag: ActiveDrag): void => {
    drag.started = true;
    options.onDraggingChange?.(true);

    const rect = drag.row.getBoundingClientRect();
    drag.grabOffsetY = drag.startY - rect.top;
    drag.dragHeight = rect.height;

    const ghost = drag.row.cloneNode(true) as HTMLElement;
    const srcSelects = drag.row.querySelectorAll("select");
    ghost.querySelectorAll("select").forEach((sel, idx) => {
      if (srcSelects[idx]) sel.selectedIndex = srcSelects[idx]!.selectedIndex;
    });
    ghost.classList.add("is-drag-ghost");
    ghost.setAttribute("aria-hidden", "true");
    ghost.style.position = "fixed";
    ghost.style.left = `${rect.left}px`;
    ghost.style.top = `${rect.top}px`;
    ghost.style.width = `${rect.width}px`;
    ghost.style.height = `${rect.height}px`;
    ghost.style.margin = "0";
    ghost.style.zIndex = "1000";
    ghost.style.pointerEvents = "none";
    document.body.appendChild(ghost);
    drag.ghost = ghost;

    drag.row.classList.add("is-drag-placeholder");
    document.body.classList.add("is-dragging-setlist");

    try {
      drag.row.setPointerCapture(drag.pointerId);
    } catch {
      // Synthetic pointer events may not have an active pointer to capture; window listeners still handle everything.
    }

    drag.lastFrame = 0;
    drag.scrollRemainder = 0;
    drag.rafId = requestAnimationFrame(scrollTick);
  };

  const updatePosition = (drag: ActiveDrag): void => {
    const listRect = container.getBoundingClientRect();
    if (drag.ghost) {
      const rawTop = drag.pointerY - drag.grabOffsetY;
      const minTop = listRect.height >= drag.dragHeight ? listRect.top - drag.dragHeight * 0.25 : 0;
      const maxTop = listRect.height >= drag.dragHeight ? listRect.bottom - drag.dragHeight * 0.75 : window.innerHeight - drag.dragHeight;
      const clampedTop = Math.max(minTop, Math.min(maxTop, rawTop));
      drag.ghost.style.top = `${clampedTop}px`;
      drag.ghost.style.left = `${listRect.left + (drag.row.getBoundingClientRect().left - listRect.left)}px`;
    }

    // Clamp the comparison Y to the visible list bounds so dragging past the edge tracks the visible edge item while scrolling
    const effectiveY = Math.max(listRect.top, Math.min(listRect.bottom, drag.pointerY));
    const otherRows = getRows().filter((r) => r !== drag.row);
    const otherCenters = rowVerticalCenters(container, otherRows, listRect);
    const targetIndex = dropIndexForY(effectiveY, otherCenters);

    if (targetIndex !== drag.currentIndex) {
      const beforeTop = captureTops(otherRows);
      const scrollTop = container.scrollTop;
      const refNode = otherRows[targetIndex] ?? null;
      container.insertBefore(drag.row, refNode);
      container.scrollTop = scrollTop;
      drag.currentIndex = targetIndex;
      if (drag.ghost) options.onLiveOrderChange?.(getRows(), drag.ghost, drag.currentIndex);
      animateFlip(container, otherRows, beforeTop);
    }
  };

  const scrollTick = (now: number): void => {
    if (!active || !active.started) return;
    const dt = active.lastFrame ? Math.min(0.05, (now - active.lastFrame) / 1000) : 0;
    active.lastFrame = now;

    if (dt > 0 && applyContainerAutoScroll(container, active.pointerY, dt, active)) {
      updatePosition(active);
    }
    active.rafId = requestAnimationFrame(scrollTick);
  };

  const cleanup = (drag: ActiveDrag): void => {
    cancelAnimationFrame(drag.rafId);
    drag.ghost?.remove();
    drag.row.classList.remove("is-drag-placeholder");
    document.body.classList.remove("is-dragging-setlist");
    for (const r of getRows()) {
      r.style.transition = "";
      r.style.transform = "";
    }
    try {
      if (drag.row.hasPointerCapture(drag.pointerId)) drag.row.releasePointerCapture(drag.pointerId);
    } catch {
      // Ignore if capture was already released.
    }
    window.removeEventListener("pointermove", onPointerMove);
    window.removeEventListener("pointerup", onPointerUp);
    window.removeEventListener("pointercancel", onPointerCancel);
    window.removeEventListener("keydown", onKeyDown);
    window.removeEventListener("blur", onBlur);
    active = null;
  };

  const finish = (commit: boolean): void => {
    if (!active) return;
    const drag = active;
    const { started, startIndex, currentIndex, row } = drag;

    if (!commit && started && currentIndex !== startIndex) {
      const otherRows = getRows().filter((r) => r !== row);
      container.insertBefore(row, otherRows[startIndex] ?? null);
    }

    cleanup(drag);

    if (started) {
      options.onDraggingChange?.(false);
      if (commit && currentIndex !== startIndex) {
        options.onReorder(startIndex, currentIndex);
      } else if (!commit && currentIndex !== startIndex) {
        options.onCancel?.();
      }
    }
  };

  const onPointerMove = (e: PointerEvent): void => {
    if (!active || e.pointerId !== active.pointerId) return;
    active.pointerY = e.clientY;
    if (!active.started) {
      if (Math.hypot(e.clientX - active.startX, e.clientY - active.startY) < DRAG_THRESHOLD_PX) return;
      startDrag(active);
    }
    e.preventDefault();
    updatePosition(active);
  };

  const onPointerUp = (e: PointerEvent): void => {
    if (!active || e.pointerId !== active.pointerId) return;
    finish(true);
  };

  const onPointerCancel = (e: PointerEvent): void => {
    if (!active || e.pointerId !== active.pointerId) return;
    finish(false);
  };

  const onKeyDown = (e: KeyboardEvent): void => {
    if (e.key === "Escape" && active?.started) {
      e.preventDefault();
      finish(false);
    }
  };

  const onBlur = (): void => {
    if (active) finish(false);
  };

  container.addEventListener("pointerdown", (e: PointerEvent) => {
    if (active) return;
    if (e.pointerType === "mouse" && e.button !== 0) return;
    const target = e.target as Element | null;
    if (!target) return;

    const row = target.closest<HTMLElement>(options.itemSelector);
    if (!row || row.parentElement !== container) return;

    const rows = getRows();
    if (rows.length < 2) return;

    const onHandle = !!target.closest(options.handleSelector);
    if (!onHandle) {
      if (target.closest(ignoreSelector)) return;
      if (e.pointerType === "touch") return;
    }

    const startIndex = rows.indexOf(row);
    if (startIndex < 0) return;

    active = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      pointerY: e.clientY,
      row,
      startIndex,
      currentIndex: startIndex,
      started: false,
      grabOffsetY: 0,
      dragHeight: 0,
      ghost: null,
      rafId: 0,
      lastFrame: 0,
      scrollRemainder: 0,
    };

    window.addEventListener("pointermove", onPointerMove, { passive: false });
    window.addEventListener("pointerup", onPointerUp);
    window.addEventListener("pointercancel", onPointerCancel);
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("blur", onBlur);
  });
}

export function setupDragInsert<T>(targetContainer: HTMLElement, options: DragInsertOptions<T>): void {
  const ignoreSelector = options.ignoreSelector ?? "button, a, input, select, textarea";
  let active: ActiveInsertDrag<T> | null = null;

  const getTargetRows = (exclude?: HTMLElement | null): HTMLElement[] =>
    Array.from(targetContainer.children).filter(
      (child): child is HTMLElement => child instanceof HTMLElement && child !== exclude && child.matches(options.targetItemSelector),
    );

  const getTargetRowsIncludingPlaceholder = (placeholder: HTMLElement | null): HTMLElement[] =>
    Array.from(targetContainer.children).filter(
      (child): child is HTMLElement => child instanceof HTMLElement && (child === placeholder || child.matches(options.targetItemSelector)),
    );

  const startDrag = (drag: ActiveInsertDrag<T>): void => {
    drag.started = true;
    options.onDraggingChange?.(true);

    const rect = drag.sourceRow.getBoundingClientRect();

    const ghost = options.createGhost ? options.createGhost(drag.payload, drag.sourceRow) : (drag.sourceRow.cloneNode(true) as HTMLElement);
    ghost.classList.add("is-drag-ghost", "is-picker-drag-ghost", "is-outside-target");
    ghost.setAttribute("aria-hidden", "true");
    ghost.style.position = "fixed";
    ghost.style.margin = "0";
    ghost.style.zIndex = "1000";
    ghost.style.pointerEvents = "none";
    document.body.appendChild(ghost);

    const ghostRect = ghost.getBoundingClientRect();
    const isRtl = getComputedStyle(drag.sourceRow).direction === "rtl";
    const rawOffsetX = isRtl ? ghostRect.width - (rect.right - drag.startX) : drag.startX - rect.left;
    drag.grabOffsetX = Math.max(16, Math.min(Math.max(16, ghostRect.width - 16), rawOffsetX));
    drag.grabOffsetY = Math.max(8, Math.min(Math.max(8, ghostRect.height - 8), drag.startY - rect.top));
    ghost.style.left = `${drag.pointerX - drag.grabOffsetX}px`;
    ghost.style.top = `${drag.pointerY - drag.grabOffsetY}px`;
    drag.ghost = ghost;

    drag.placeholder = options.createPlaceholder(drag.payload, drag.sourceRow);
    drag.localSession = options.createLocalSession?.(drag.payload, drag.sourceRow, drag.sourceContainer) ?? null;
    drag.sourceRow.classList.add("is-drag-source");
    targetContainer.classList.add("is-drop-ready");
    document.body.classList.add("is-dragging-setlist");

    drag.lastFrame = 0;
    drag.scrollRemainder = 0;
    drag.rafId = requestAnimationFrame(scrollTick);
  };

  const updatePosition = (drag: ActiveInsertDrag<T>): void => {
    if (drag.ghost) {
      drag.ghost.style.left = `${drag.pointerX - drag.grabOffsetX}px`;
      drag.ghost.style.top = `${drag.pointerY - drag.grabOffsetY}px`;
    }

    const listRect = targetContainer.getBoundingClientRect();
    const overTarget = isPointInRect(drag.pointerX, drag.pointerY, listRect);
    targetContainer.classList.toggle("is-drop-active", overTarget);

    const otherRows = getTargetRows(drag.placeholder);

    if (overTarget && drag.placeholder) {
      if (drag.localSession) {
        drag.localSession.clear();
        drag.overLocal = false;
      }
      const otherCenters = rowVerticalCenters(targetContainer, otherRows, listRect);
      const nextIndex = dropIndexForY(drag.pointerY, otherCenters);

      if (!drag.overTarget || nextIndex !== drag.targetIndex) {
        const beforeTop = captureTops(otherRows);
        const scrollTop = targetContainer.scrollTop;
        const refNode = otherRows[nextIndex] ?? null;
        targetContainer.insertBefore(drag.placeholder, refNode);
        targetContainer.scrollTop = scrollTop;
        drag.overTarget = true;
        drag.targetIndex = nextIndex;
        options.onLiveTargetChange?.(getTargetRowsIncludingPlaceholder(drag.placeholder), drag.placeholder, nextIndex);
        animateFlip(targetContainer, otherRows, beforeTop);
      }
      drag.ghost?.classList.remove("is-outside-target");
    } else {
      if (drag.overTarget) {
        const beforeTop = captureTops(otherRows);
        const scrollTop = targetContainer.scrollTop;
        drag.placeholder?.remove();
        targetContainer.scrollTop = scrollTop;
        drag.overTarget = false;
        drag.targetIndex = null;
        drag.scrollRemainder = 0;
        options.onLiveTargetChange?.(otherRows, null, null);
        animateFlip(targetContainer, otherRows, beforeTop);
      }
      drag.overLocal = drag.localSession ? drag.localSession.update(drag.pointerX, drag.pointerY) : false;
      drag.ghost?.classList.toggle("is-outside-target", !drag.overLocal);
    }
  };

  const scrollTick = (now: number): void => {
    if (!active || !active.started) return;
    const dt = active.lastFrame ? Math.min(0.05, (now - active.lastFrame) / 1000) : 0;
    active.lastFrame = now;

    if (dt > 0) {
      if (active.overTarget) {
        if (applyContainerAutoScroll(targetContainer, active.pointerY, dt, active)) {
          updatePosition(active);
        }
      } else if (
        active.localSession &&
        isPointInRect(active.pointerX, active.pointerY, active.localSession.scrollContainer.getBoundingClientRect()) &&
        applyContainerAutoScroll(active.localSession.scrollContainer, active.pointerY, dt, active)
      ) {
        updatePosition(active);
      }
    }
    active.rafId = requestAnimationFrame(scrollTick);
  };

  const cleanup = (drag: ActiveInsertDrag<T>): void => {
    cancelAnimationFrame(drag.rafId);
    drag.ghost?.remove();
    drag.placeholder?.remove();
    drag.sourceRow.classList.remove("is-drag-source");
    targetContainer.classList.remove("is-drop-ready", "is-drop-active");
    document.body.classList.remove("is-dragging-setlist");
    for (const r of getTargetRows()) {
      r.style.transition = "";
      r.style.transform = "";
    }
    window.removeEventListener("pointermove", onPointerMove);
    window.removeEventListener("pointerup", onPointerUp);
    window.removeEventListener("pointercancel", onPointerCancel);
    window.removeEventListener("keydown", onKeyDown, true);
    window.removeEventListener("blur", onBlur);
    active = null;
  };

  const finish = (commit: boolean): void => {
    if (!active) return;
    const drag = active;
    const { started, overTarget, overLocal, targetIndex, payload, localSession } = drag;

    if (started) suppressNextClick();
    cleanup(drag);

    if (started) {
      if (commit && overTarget && targetIndex !== null) {
        localSession?.cancel();
        options.onDraggingChange?.(false);
        options.onDrop(payload, targetIndex);
      } else if (commit && overLocal && localSession) {
        options.onLiveTargetChange?.(getTargetRows(), null, null);
        options.onDraggingChange?.(false);
        localSession.commit();
      } else {
        localSession?.cancel();
        options.onLiveTargetChange?.(getTargetRows(), null, null);
        options.onDraggingChange?.(false);
      }
    }
  };

  const onPointerMove = (e: PointerEvent): void => {
    if (!active || e.pointerId !== active.pointerId) return;
    active.pointerX = e.clientX;
    active.pointerY = e.clientY;
    if (!active.started) {
      if (Math.hypot(e.clientX - active.startX, e.clientY - active.startY) < DRAG_THRESHOLD_PX) return;
      startDrag(active);
    }
    e.preventDefault();
    updatePosition(active);
  };

  const onPointerUp = (e: PointerEvent): void => {
    if (!active || e.pointerId !== active.pointerId) return;
    active.pointerX = e.clientX;
    active.pointerY = e.clientY;
    if (active.started) updatePosition(active);
    finish(true);
  };

  const onPointerCancel = (e: PointerEvent): void => {
    if (!active || e.pointerId !== active.pointerId) return;
    finish(false);
  };

  const onKeyDown = (e: KeyboardEvent): void => {
    if (e.key === "Escape" && active) {
      if (active.started) {
        e.preventDefault();
        e.stopPropagation();
      }
      finish(false);
    }
  };

  const onBlur = (): void => {
    if (active) finish(false);
  };

  for (const sourceContainer of options.sourceContainers) {
    sourceContainer.addEventListener("dragstart", (e: DragEvent) => {
      const target = e.target as Element | null;
      if (target?.closest(options.sourceItemSelector)) {
        e.preventDefault();
      }
    });

    sourceContainer.addEventListener("pointerdown", (e: PointerEvent) => {
      if (active) return;
      if (e.pointerType === "mouse" && e.button !== 0) return;
      const target = e.target as Element | null;
      if (!target) return;

      const row = target.closest<HTMLElement>(options.sourceItemSelector);
      if (!row || !sourceContainer.contains(row)) return;

      const onHandle = !!(options.sourceHandleSelector && target.closest(options.sourceHandleSelector));
      if (!onHandle) {
        if (target.closest(ignoreSelector)) return;
        if (e.pointerType === "touch") return;
      }

      const payload = options.getPayload(row);
      if (payload === null) return;

      active = {
        pointerId: e.pointerId,
        startX: e.clientX,
        startY: e.clientY,
        pointerX: e.clientX,
        pointerY: e.clientY,
        sourceContainer,
        sourceRow: row,
        payload,
        started: false,
        grabOffsetX: 0,
        grabOffsetY: 0,
        ghost: null,
        placeholder: null,
        localSession: null,
        overTarget: false,
        overLocal: false,
        targetIndex: null,
        rafId: 0,
        lastFrame: 0,
        scrollRemainder: 0,
      };

      window.addEventListener("pointermove", onPointerMove, { passive: false });
      window.addEventListener("pointerup", onPointerUp);
      window.addEventListener("pointercancel", onPointerCancel);
      window.addEventListener("keydown", onKeyDown, true);
      window.addEventListener("blur", onBlur);
    });
  }
}
