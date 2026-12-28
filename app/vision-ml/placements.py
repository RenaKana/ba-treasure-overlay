"""Image-to-rectangle search. Never treat reserved cells as observations."""

from dataclasses import dataclass, field
from functools import lru_cache
import math
from time import monotonic

import cv2
import numpy as np

from synth import P
from vision import board_tile

# Same exhaustive-fit time budget as GLOBAL_BUDGET_MS in partial_recognition.rs.
# An interrupted search cannot prove that the best solution is unique.
FIT_SECONDS = 3.0
# The desktop matcher uses at least 45 pixels per anchor on its 32 x 32
# raster. An antialiased reference contributes less than an opaque core.
MIN_SUPPORT = 45
FILLS = (0.68, 0.74, 0.80, 0.88, 0.94, 1.0)
MAX_SPREAD = 0.13
MASK_WEIGHT = 0.15


def indexes(x, y, w, h):
    return tuple((y + j) * 9 + (x + i) for j in range(h) for i in range(w))


def bits(indices):
    return sum(1 << i for i in indices)


@lru_cache(None)
def positions(w, h):
    return tuple((x, y, indexes(x, y, w, h)) for y in range(6 - h) for x in range(10 - w))


def variants(shape):
    w, h = shape
    yield w, h
    if w != h:
        yield h, w


def matrices(card, w, h, step=3):
    # Restore the aspect ratio of the 154 x 124 card after the square network
    # crop. Fit its foreground hull at every rotation, not the card rectangle.
    mask = np.uint8(card[:, :, 3] > 0.5)
    # A corner decoration (even a few surviving pixels) can stretch the
    # entire bounding box. Use the main connected artwork ONLY for the
    # fit. Join one sampling cell on each side of a fine gap first; the
    # original, unexpanded soft image still supplies all match evidence.
    expanded = cv2.dilate(mask, np.ones((3, 3), np.uint8))
    n, labels, stats, _ = cv2.connectedComponentsWithStats(expanded)
    if n > 2:
        main = 1 + stats[1:, -1].argmax()
        mask[labels != main] = 0
    points = cv2.findNonZero(mask)
    if points is None:
        return []
    xy = cv2.convexHull(points).reshape(-1, 2)
    angles = np.deg2rad(np.arange(0, 180, step))
    c, s = np.cos(angles), np.sin(angles)
    rotation = np.stack([c, s, -s, c], axis=1).reshape(-1, 2, 2) * [154 / 124, 1.0]
    coords = rotation @ xy.T
    lo, hi = coords.min(2), coords.max(2)
    shape = np.array([w, h])
    scale = (shape / (hi - lo + 1)).min(1)
    affine = np.concatenate([rotation, -(hi + lo)[:, :, None] / 2], axis=2)
    # Some legal icons occupy only two thirds of their footprint. Sweep
    # the same range for every card, regardless of its identity.
    transforms = np.concatenate([affine * (scale * f)[:, None, None] for f in FILLS])
    transforms[:, :, 2] += shape / 2
    return transforms


def raster(card, transform, w, h, size, dst=None):
    # A transform gives continuous tile coordinates; sample at pixel centers.
    m = transform * size
    m[:, 2] -= 0.5
    return cv2.warpAffine(card, m, (w * size, h * size), dst=dst, flags=cv2.INTER_LINEAR)


def tiles(batch, w, h, size):
    return (
        batch.reshape(-1, h, size, w, size, 4).transpose(0, 1, 3, 2, 4, 5).reshape(-1, w * h, size, size, 4)
    )


@dataclass
class Candidate:
    rect: tuple
    anchors: tuple
    footprint: int
    error: float = math.inf
    score: float = -math.inf
    evidence: list = field(default_factory=list)
    support: list = field(default_factory=list)
    joint: float | None = None


def palette(background):
    color = np.median(background, axis=0)
    spread = np.clip(np.median(np.linalg.norm(background - color, axis=1)) * 2, 0.035, MAX_SPREAD)
    return color, spread


def refine_matte(layer, raw, *, card=False, floor=None):
    """Recover holes in chains/rings using the background the reader identified.
    Only adjust pixels of the predicted object. Never add disconnected ink."""
    alpha = layer[:, :, 3]
    rgb = np.float32(raw) / 255
    background = rgb[alpha < 0.06]
    if alpha.max() < 0.5:
        return layer
    # Keep the local shading on a textured surface. A hollow object can
    # make its own ink look like background: use an exposed-floor reference
    # only if the local estimate disagrees and that floor is visible here.
    # On a heavily printed floor only a few pixels may be unambiguous.
    # Expand that seed into the least opaque tail, not the object interior.
    if not card and 0 < len(background) < 0.025 * alpha.size:
        background = rgb[alpha <= np.percentile(alpha, 2.5)]
    local = palette(background) if len(background) >= 0.025 * alpha.size else None
    if floor is not None:
        center, width = floor
        if local is None or np.linalg.norm(local[0] - center) > width:
            if np.mean(np.linalg.norm(rgb - center, axis=2) < width) >= 0.025:
                local = floor
    if local is None:
        return layer
    color, spread = local
    dist = np.linalg.norm(rgb - color, axis=2)
    if not card:
        # A tiny patch of unprinted water can make the local estimate far
        # too narrow. Discount texture weak relative to the visible ink.
        contrast = np.percentile(dist[alpha >= 0.5], 90)
        # Reflections can change a saturated substrate by up to its chroma
        # (range of RGB channels); don't wash out ink on nearly neutral ice.
        spread = max(spread, min(max(MAX_SPREAD, np.ptp(color)), contrast / 3))
    matte = np.clip(alpha * 1.3 - 0.01, 0, 1) * np.clip(dist / spread - 0.2, 0, 1)
    return np.dstack([rgb * matte[:, :, None], matte])


def distances(bank, queries, side):
    """Jointly fit the exposed background color and the card image.

    For a given premultiplied template T (opacity a), minimize
    ||observed - T - (1-a)*background||^2 over a constant RGB background.
    This allows the artwork to sit on a surface different from its card.
    Keep soft overlap evidence for thin or very low-contrast ink.
    """
    # Rotate the small queries back to the unrotated card, not the entire
    # template bank four times. Columns correspond to (turn, anchor) pairs.
    crops = []
    for query, raw in queries.values():
        q = cv2.resize(query, (side, side), interpolation=cv2.INTER_AREA)
        rgb = cv2.resize(raw, (side, side), interpolation=cv2.INTER_AREA)
        crops.append(np.dstack([rgb, q[:, :, 3]]))
    observed = np.stack([np.rot90(patch, -r) for r in range(4) for patch in crops])
    q = np.ascontiguousarray(observed[:, :, :, 3].reshape(len(observed), -1))
    rgb = np.ascontiguousarray(observed[:, :, :, :3].reshape(len(observed), -1, 3))
    images = bank.reshape(-1, side * side, 4)
    a = np.ascontiguousarray(images[:, :, 3])
    norm = np.einsum("nd,nd->n", a, a)[:, None]
    b = 1 - a
    color = np.ascontiguousarray(images[:, :, :3].reshape(len(images), -1))
    power = np.einsum("nd,nd->n", color, color)[:, None]
    bc = np.einsum("nd,ndc->nc", b, images[:, :, :3])
    mass = np.einsum("nd,nd->n", b, b)[:, None]
    mask_error = 1 - 2 * (a @ q.T) / (norm + (q * q).sum(1) + 1e-6)
    residual = power + (rgb * rgb).sum((1, 2)) - 2 * (color @ rgb.reshape(len(rgb), -1).T)
    z = (b @ rgb.transpose(1, 0, 2).reshape(side * side, -1)).reshape(len(images), -1, 3) - bc[:, None, :]
    residual -= np.einsum("nvc,nvc->nv", z, z) / (mass + 1.0e-6)
    rmse = np.sqrt(np.maximum(0, residual) / (3 * side**2))
    error = np.where(norm > 0, rmse + MASK_WEIGHT * mask_error, 1.0)
    return error.reshape(*bank.shape[:2], 4, len(queries))


def native_error(raw, piece):
    """Fit a separate floor colour for each pose, using the original pixels."""
    ref = cv2.resize(piece, raw.shape[1::-1], interpolation=cv2.INTER_LINEAR)
    bg = 1 - ref[:, :, 3:]
    delta = np.float32(raw) / 255 - ref[:, :, :3]
    colour = np.einsum("ij,ijc->c", bg[:, :, 0], delta) / (np.sum(bg * bg) + 1e-6)
    return float(np.sqrt(np.mean(np.square(delta - bg * colour))))


def propose(card, item, shape, cells, queries, source=None):
    """Coarse alignment, jointly over ALL exposed pieces of a rectangle."""
    side = 16
    w, h = shape
    # The allowable footprints only depend on the current observations.
    # Avoid building a template bank for a card with no possible anchors.
    possible = {}
    for width, height in dict.fromkeys(((w,h), (h,w))):
        options = []
        for x, y, indices in positions(width, height):
            if any(cells[i] not in ("unknown","fragment") for i in indices):
                continue
            loc = [(k,i) for k,i in enumerate(indices) if i in queries]
            if loc and len(loc) < len(indices):
                options.append((x,y,indices,loc))
        possible[width,height] = options
    if not any(possible.values()):
        return []
    transforms = matrices(card, w, h)
    if not len(transforms):
        return []
    base = np.empty((len(transforms), h*side, w*side, 4), dtype=card.dtype)
    for m, dest in zip(transforms, base):
        raster(card, m, w, h, side, dst=dest)
    # Prefer the ordinary fill range on near ties. A smaller template can
    # explain a sparse corner but must actually improve reconstruction.
    penalty = np.repeat(0.08 * np.maximum(0, 0.84 - np.array(FILLS)), len(base) // len(FILLS))
    errors_by_view = distances(tiles(base, w, h, side), queries, side)
    original_index = np.arange(w * h).reshape(h, w)
    poses = {}
    for r in range(4):
        width, height = (h, w) if r % 2 else (w, h)
        original = np.rot90(original_index, r).ravel()
        dist = {k: errors_by_view[:, :, r, j] for j, k in enumerate(queries)}
        for x, y, indices, loc in possible[width,height]:
            errors = sum(dist[i][:, original[k]] for k, i in loc) / len(loc) + penalty
            best = int(np.argmin(errors))
            error = float(errors[best])
            rect = (item, x, y, width, height)
            poses.setdefault(rect, []).append((error, r, best, indices, loc))

    result = []
    for rect, choices in poses.items():
        choices.sort()
        _, _, _, width, height = rect
        # Allow a coarse sample of edge displacement. On a one-tile
        # strip both flanks can move independently under downsampling.
        single = len(choices[0][-1]) == 1
        tolerance = 0
        if single and w != h:
            tolerance = MASK_WEIGHT / side * (2 if min(w, h) == 1 else 1)
        options = []
        for error, r, best, indices, loc in choices:
            if options and (not tolerance or error > choices[0][0] + tolerance):
                break
            patch = np.rot90(raster(card, transforms[best], w, h, P), r)
            pieces = tiles(patch, width, height, P)[0]
            candidate = Candidate(rect, tuple(i for _, i in loc), bits(indices), error)
            options.append((candidate, [pieces[k] for k, _ in loc]))
        if len(options) > 1 and source is not None:
            raw = board_tile(*source, options[0][0].anchors[0])
            residuals = [native_error(raw, parts[0]) for _, parts in options]
            # Penalize extra residual, not absolute contrast: a tiny corner
            # on a textured floor may fit worse than an almost blank patch.
            for (c, _), err in zip(options, residuals, strict=True):
                c.error += err - min(residuals)
        result.extend(options)
    return result


def shared_ink(query, reference):
    """Equivalent pixels supported by BOTH mattes and their observed colors."""
    a, b = query[:, :, 3:], reference[:, :, 3:]
    # Compare colors at the lower opacity without unpremultiplying faint
    # edges. A 20% color shift costs one sigma; texture alone isn't ink.
    delta = (query[:, :, :3] * b - reference[:, :, :3] * a) / np.maximum(0.01, np.maximum(a, b))
    similarity = np.exp(-np.sum(delta**2, axis=2) / (2 * 0.20**2))
    # These mattes estimate the same physical object, not two independent
    # events. A shared half-covered edge contributes half a pixel, not 1/4.
    return float(np.sum(np.minimum(a, b)[:, :, 0] * similarity))


def visible_item(c, pieces):
    """Reassemble only observed pieces, with the same holes in both views."""
    _, x, y, w, h = c.rect
    view = np.zeros((h, w, P, P, 4), np.float32)
    for i, piece in zip(c.anchors, pieces, strict=True):
        view[i // 9 - y, i % 9 - x] = piece
    image = view.transpose(0, 2, 1, 3, 4).reshape(h * P, w * P, 4)
    return cv2.resize(image, (P, P), interpolation=cv2.INTER_AREA)


def classify(net, rgba, cells, shapes, counts, pixels, *, source=None):
    if "fragment" not in cells:
        return []
    empty = [i for i, c in enumerate(cells) if c == "empty"]
    floor = palette(np.float32(pixels[empty, 3:-3, 3:-3]).reshape(-1, 3) / 255) if empty else None
    q = {
        i: (
            cv2.resize(refine_matte(rgba[i], pixels[i], floor=floor), (P, P), interpolation=cv2.INTER_AREA),
            np.float32(pixels[i]) / 255,
        )
        for i, c in enumerate(cells)
        if c == "fragment"
    }
    groups = []
    for item, (shape, count) in enumerate(zip(shapes, counts)):
        if count:
            card = refine_matte(rgba[45 + item], pixels[45 + item], card=True)
            groups.extend(propose(card, item, shape, cells, q, source))
    if not groups:
        return []
    query = [q[i][0] for c, _ in groups for i in c.anchors]
    refs = [r for _, pieces in groups for r in pieces]
    multi = [(c, parts) for c, parts in groups if len(c.anchors) > 1]
    for c, parts in multi:
        query.append(visible_item(c, (q[i][0] for i in c.anchors)))
        refs.append(visible_item(c, parts))
    logits = iter(net.compare(np.stack(query), np.stack(refs)).tolist())
    for c, parts in groups:
        c.evidence = [next(logits) for i in c.anchors]
        c.support = [shared_ink(q[i][0], piece) for i, piece in zip(c.anchors, parts)]
        # Use the learned match and keep geometric overlap discriminative
        # even when logits saturate. Each observation contributes once.
        c.score = sum(max(-8.0, min(8.0, v)) - 9 * c.error for v in c.evidence)
    for c, _ in multi:
        # These are two scales of the same pixels, not independent votes.
        # A shared blank mask by itself is not evidence of an item match.
        c.joint = next(logits)
        if joint_match(c):
            # Use registration error to rank layouts, not to reverse the
            # comparator's decision about the visible item.
            c.score = max(c.score, c.joint - 9 * c.error)
    # Two poses of one footprint are NOT competing layouts. Keep the
    # strongest match for each footprint before the inventory search.
    winners = {}
    for c, _ in groups:
        if c.rect not in winners or c.score > winners[c.rect].score:
            winners[c.rect] = c
    return list(winners.values())


def joint_match(c):
    return c.joint is not None and c.joint > 0 and any(
        score > 0 and ink >= MIN_SUPPORT
        for score, ink in zip(c.evidence, c.support, strict=True)
    )


def feasibility(shapes, deadline):
    """Check completed silhouettes separately from the inventory still in play."""
    masks = [
        tuple(bits(indices) for w, h in variants(shape) for x, y, indices in positions(w, h))
        for shape in shapes
    ]

    @lru_cache(maxsize=8192)
    def tiled(done):
        # A lone gray mark is not a completed object. Every completed cell
        # must belong to a whole rectangle, including for a Finish card.
        if monotonic() >= deadline:
            raise TimeoutError
        if not done:
            return True
        anchor = done & -done
        return any(tiled(done ^ m) for group in masks for m in group if m & anchor and m & done == m)

    @lru_cache(maxsize=8192)
    def fits(used, counts):
        if monotonic() >= deadline:
            raise TimeoutError
        if not any(counts):
            return True
        if sum(n * w * h for n, (w, h) in zip(counts, shapes)) > 45 - used.bit_count():
            return False
        choices = [([m for m in ms if not m & used], i) for i, ms in enumerate(masks) if counts[i]]
        if any(len(options) < counts[k] for options, k in choices):
            return False
        options, k = min(choices, key=lambda entry: len(entry[0]))
        residual = list(counts)
        residual[k] -= 1
        return any(fits(used | m, tuple(residual)) for m in options)

    return fits, tiled


def supported_item(c):
    """Pool only anchors fitted to the same physical rectangle and pose."""
    support = c.support
    if not support or len(support) != len(c.anchors):
        return False
    if min(support) >= MIN_SUPPORT:
        return True
    # A partial match needs one independently strong observation. Use a
    # square-root budget for accumulated background noise; no single dense
    # tile can excuse a blank patch. The per-tile floor is the area of the
    # single-anchor criterion at half its linear extent.
    return (
        len(support) > 1
        and max(support) >= MIN_SUPPORT
        and min(support) >= MIN_SUPPORT / 4
        and sum(support) >= MIN_SUPPORT * math.sqrt(len(support))
        and c.score > 0
    )


def resolve(cells, shapes, counts, candidates, *, disputed=None):
    """Find two distinct best non-overlapping explanations or abstain."""
    anchors = {i for i, s in enumerate(cells) if s == "fragment"}
    fixed = bits(i for i, s in enumerate(cells) if s in ("empty", "completed"))
    allowed = [c for c in candidates if c.error < 0.65 and (min(c.evidence) > -4 or joint_match(c))]
    by_anchor = {
        i: sorted([c for c in allowed if i in c.anchors], key=lambda c: -c.score / len(c.anchors))
        for i in anchors
    }
    deadline = monotonic() + FIT_SECONDS
    fits, tiled = feasibility(shapes, deadline)
    best = []

    def visit(todo, used, left, total, chosen):
        if monotonic() >= deadline:
            raise TimeoutError
        if not todo:
            if fits(used, tuple(left)):
                best.append((total, chosen))
                best.sort(key=lambda x: -x[0])
                del best[2:]
            return
        viable = {i: [c for c in by_anchor[i] if not c.footprint & used and left[c.rect[0]]] for i in todo}
        options = min(viable.values(), key=len)
        if not options:
            return
        if (
            len(best) == 2
            and total + sum(v[0].score / len(v[0].anchors) for v in viable.values()) <= best[1][0]
        ):
            return
        for c in options:
            residual = left.copy()
            residual[c.rect[0]] -= 1
            visit(todo.difference(c.anchors), used | c.footprint, residual, total + c.score, chosen + [c])

    try:
        if not tiled(bits(i for i, s in enumerate(cells) if s == "completed")):
            return [], "incomplete_silhouette", None
        visit(anchors, fixed, list(counts), 0.0, [])
    except TimeoutError:
        return [], "fit_timeout", None
    finally:
        fits.cache_clear()
        tiled.cache_clear()
    if not best:
        return [], "no_supported_layout", None
    margin = best[0][0] - best[1][0] if len(best) > 1 else None
    chosen = best[0][1]
    if margin is not None and margin < 1.0:
        # Both plans already satisfy the inventory and geometry checks.
        # A near tie stays provisional; reserve the better supported plan
        # when it also reconstructs the visible pixels more accurately.
        runner_up = best[1][1]
        if not all(map(supported_item, chosen)) and all(map(supported_item, runner_up)):
            def residual(plan):
                return sum(c.error * len(c.anchors) for c in plan)

            if residual(runner_up) < residual(chosen):
                chosen, runner_up = runner_up, chosen
        if disputed is not None:
            other = {c.rect for c in runner_up}
            disputed.update(c.rect for c in chosen if c.rect not in other)
        return chosen, "ambiguous_layout", margin
    if any(not supported_item(c) for c in chosen):
        return chosen, "insufficient_ink", margin
    # A logit cutoff can remove the better pixel fit before the layout
    # search. A lone observation with net negative evidence then wins by
    # default. Keep reserving it, but do not present it as verified.
    weak = {
        c.rect for c in chosen
        if c.score / len(c.anchors) < -2
        or (len(c.anchors) == 1 and c.score < 0 and any(
            alt.anchors == c.anchors and alt.error < c.error for alt in candidates
        ))
    }
    if weak:
        if disputed is not None:
            disputed.update(weak)
        return chosen, "weak_match", margin
    return chosen, None, margin
