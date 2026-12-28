"""Offline image inspection; does not open the game or send any input."""

from time import monotonic, perf_counter

import numpy as np

from placements import FIT_SECONDS, MIN_SUPPORT, bits, classify, feasibility, indexes, joint_match, resolve, supported_item
from synth import BLOCKED, FRAGMENT
from vision import GeometryError, light_cut

# The provisional pass may add at most one normal model frame's CPU time.
PREVIEW_SECONDS = 0.050


def valid_hud(header):
    counts, shapes, finish = header["counts"], header["shapes"], header["finish"]
    if not all(isinstance(field, list) and len(field) == 3 for field in (counts, shapes, finish)):
        return False
    if not all(type(n) is int and n >= 0 for n in counts) or not all(type(x) is bool for x in finish):
        return False
    for shape in shapes:
        if not isinstance(shape, list) or len(shape) != 2 or not all(type(n) is int and n > 0 for n in shape):
            return False
        if max(shape) > 9 or min(shape) > 5:
            return False
    return type(header["remaining"]) is int and 0 <= header["remaining"] <= 45


def fragment_hypotheses(cells, probs, quality, pixels):
    """Let a reader/quality disagreement reach the joint card fit."""
    review = []
    for i, state in enumerate(cells):
        if state != "blocked":
            continue
        if quality is None or light_cut(pixels[i]):
            continue
        # A quality warning alone cannot remove a reader fragment: doing so
        # would also ban every rectangle containing the neighboring pieces.
        label = probs[i].argmax()
        if label == FRAGMENT:
            review.append(i)
        elif label == BLOCKED and probs[i, :BLOCKED].argmax() == FRAGMENT:
            clear, corrupt, gray = quality[i]
            if clear * probs[i, FRAGMENT] > (corrupt + gray) * probs[i, BLOCKED]:
                review.append(i)
    return review if review or "blocked" not in cells else None


def verified_pose(c, review, probs, quality):
    """Weigh a texture warning against the model's match to this item."""
    if joint_match(c) and supported_item(c):
        return True
    for i, match, ink in zip(c.anchors, c.evidence, c.support, strict=True):
        if i not in review:
            continue
        if ink < MIN_SUPPORT or match <= 0:
            return False
        if probs[i].argmax() == FRAGMENT:
            # Without corroborating pieces, compare the card score with
            # the texture log odds. A flat obstruction can fool the reader.
            clear, corrupt, gray = quality[i]
            # A near-tie between fragment and obstruction contributes
            # less support than a decisive appearance classification.
            joint = clear * probs[i, FRAGMENT]
            if match - 9 * c.error <= np.log((corrupt + gray) / max(1e-12, joint)):
                return False
    return True


def recovery_plan(cells, candidates, shapes, counts):
    """Maximize explained fragments, then match score, on a solvable board."""
    if max(counts) > 7:  # Same inventory limit as the desktop projection.
        return []
    anchors = {i for i, s in enumerate(cells) if s == "fragment"}
    fixed = bits(i for i, s in enumerate(cells) if s in ("empty", "completed"))
    blocked = bits(i for i, s in enumerate(cells) if s == "blocked")
    by_anchor = {i: [] for i in anchors}
    for c in candidates:
        cover = set(c.anchors)
        if (
            not cover
            or not cover <= anchors
            or c.footprint & (fixed | blocked)
            or not counts[c.rect[0]]
            or c.error >= 0.65
            or not supported_item(c)
            # Below the comparison score's lower clipping point, ink
            # alone can match many wrong poses on a patterned floor.
            or not (min(c.evidence) > -8 or joint_match(c))
        ):
            continue
        for i in cover:
            by_anchor[i].append((c, cover))
    by_anchor = {i: options for i, options in by_anchor.items() if options}
    if not by_anchor:
        return []
    for options in by_anchor.values():
        options.sort(key=lambda p: (-p[0].score / len(p[1]), p[0].rect))

    deadline = monotonic() + PREVIEW_SECONDS
    fits, tiled = feasibility(shapes, deadline)
    best, plan = (0, 0.0), []

    def visit(todo, used, left, covered, total, picked):
        nonlocal best, plan
        if monotonic() >= deadline:
            raise TimeoutError
        viable = {}
        for i in todo:
            options = [(c, cover) for c, cover in by_anchor[i]
                       if not c.footprint & used and left[c.rect[0]] and cover <= todo]
            if options:
                viable[i] = options
        upper = (covered + len(viable),
                 total + sum(v[0][0].score / len(v[0][1]) for v in viable.values()))
        if upper <= best or not fits(used, left):
            return
        if (covered, total) > best:
            best, plan = (covered, total), picked
        if not viable:
            return
        i = min(viable, key=lambda i: (len(viable[i]), i))
        for c, cover in viable[i]:
            residual = list(left)
            residual[c.rect[0]] -= 1
            visit(todo - cover, used | c.footprint, tuple(residual),
                  covered + len(cover), total + c.score, picked + [c])
        # A stray/unreadable observation must not discard other fits.
        visit(todo - {i}, used, left, covered, total, picked)

    try:
        if tiled(bits(i for i, s in enumerate(cells) if s == "completed")):
            visit(set(by_anchor), fixed, tuple(counts), 0, 0.0, [])
    except TimeoutError:
        # Only return already-proven feasible plans; this pass cannot confirm.
        pass
    finally:
        fits.cache_clear()
        tiled.cache_clear()
    return plan


def preview(cells, recovered, chosen, disputed, reason):
    """Tentative rectangles reserve space without changing observations."""
    unread = {i for i, state in enumerate(cells) if state in ("fragment", "blocked")}
    rejected = set()
    if reason == "incomplete_silhouette":
        rejected.update(i for i, state in enumerate(cells) if state == "completed")
    placed, tentative = [], []
    for c in chosen or recovered:
        if not unread.issuperset(c.anchors):
            continue
        unread.difference_update(c.anchors)
        if (chosen and c.rect not in disputed and supported_item(c)
                and c.score / len(c.anchors) >= -2
                and not any(cells[i] == "blocked" for i in c.anchors)):
            placed.append(c.rect)
        else:
            tentative.append(c.rect)
            rejected.update(c.anchors)
    return dict(placed=sorted(placed), tentative=sorted(tentative),
                unread=sorted(unread), rejected=sorted(rejected))



def visually_confirmed(net, pixels, cells, probs, shapes, counts, rgba):
    """A pose vote is not permission to fill an unseen tile.

    All visible anchors must independently agree. An observed blank, another
    object or an exhausted card invalidates the *whole* proposed solution.
    Use the same remaining-inventory and completed-tiling checks as resolve.
    """
    matcher = getattr(net, "pose", None)
    if not matcher or not any(c in ("blocked","fragment") for c in cells):
        return None
    warnings = {i for i,c in enumerate(cells) if c=="blocked"}
    if warnings:
        if net.quality is None:
            return None
        # Only an independent reading of actual ink can be reviewed.
        # A confident obstruction or an empty/covered runner-up is final.
        for i in warnings:
            clear, corrupt, gray = net.quality[i]
            if (probs[i, :BLOCKED].argmax() != FRAGMENT or corrupt > .90 or gray > .5
                    or (clear <= .5 and probs[i,FRAGMENT] <= .5)):
                return None
        cells = ["fragment" if i in warnings else c for i,c in enumerate(cells)]
    votes = matcher.propose(pixels, cells, shapes, counts, rgba[...,3], warnings)
    if len(votes) != cells.count("fragment"):
        return None
    for i in warnings:
        # A bright design can trip the optical flash guard even when both
        # networks agree. Other disagreements need TWO unflagged anchors
        # independently predicting the identical physical object.
        bright = (net.quality[i,0] > .5 and probs[i,FRAGMENT] > .5 and light_cut(pixels[i]))
        if not bright and sum(j not in warnings and box==votes[i] for j,box in votes.items()) < 2:
            return None
    boxes = sorted(set(votes.values()))
    used = bits(i for i, v in enumerate(cells) if v in ("empty", "completed"))
    left = list(counts)
    for rect in boxes:
        slot, x, y, w, h = rect
        indices = indexes(x, y, w, h)
        mask = bits(indices)
        if (used & mask or left[slot] == 0 or "unknown" not in (cells[i] for i in indices)
                or any(votes[i] != rect for i in indices if i in votes)):
            return None
        used |= mask
        left[slot] -= 1
    fits, tiled = feasibility(shapes, monotonic()+FIT_SECONDS)
    try:
        if tiled(bits(i for i, s in enumerate(cells) if s == "completed")) and fits(used, tuple(left)):
            return cells, boxes, votes
    except TimeoutError:
        return None
    finally:
        fits.cache_clear()
        tiled.cache_clear()
    return None



def check_tentative(net, marks, pixels, cells, shapes, counts):
    """Don't reserve an already-weak guess against a conflicting card match.

    This pass can only remove a tentative rectangle. Verified pieces, the
    original hit and the inspector's candidates remain available to correct.
    An unrecognised card set continues through the general matcher unchanged.
    """
    matcher = getattr(net, "pose", None)
    if not matcher or not marks["tentative"] or not matcher.knows_cards(pixels, shapes, counts):
        return
    # One corner can look plausible in many orientations. Multi-anchor
    # proposals already have an independent within-object consistency check.
    retained, unread = [], set(marks["unread"])
    for rect in marks["tentative"]:
        _, x, y, w, h = rect
        hits = [i for i in indexes(x,y,w,h) if cells[i] in ("fragment","blocked")]
        if len(hits) == 1:
            i = hits[0]
            choices = matcher.scores(pixels, [i], shapes, counts)[i]
            if choices:
                _, (slot,a,b,dx,dy) = choices[0]
                if (slot,i%9-dx,i//9-dy,a,b) != rect:
                    unread.add(i)
                    continue
        retained.append(rect)
    marks.update(tentative=retained,unread=sorted(unread))


def analyze(net, image, header, detail=False):
    start = perf_counter()
    try:
        cells, probs, rgba, pixels = net.read(image, header)
    except GeometryError as exc:
        return {
            "cells": [],
            "status": "paused",
            "placements": [],
            "reason": "invalid_geometry",
            "message": str(exc),
            "margin": None,
            "neural_ms": 0.0,
            "total_ms": round((perf_counter() - start) * 1000, 3),
        }
    result = {"cells": cells, "status": "paused", "placements": [], "reason": None, "margin": None}
    counts, shapes = header["counts"], header["shapes"]
    if getattr(net,"pose",None) is not None and valid_hud(header):
        cells = net.pose.silhouettes(pixels,cells,shapes,probs,net.quality)
        result["cells"] = cells
    candidates, chosen, disputed = [], [], set()
    proposed = cells
    if not valid_hud(header):
        result["reason"] = "invalid_hud"
    elif cells.count("unknown") != header["remaining"]:
        result["reason"] = "cover_count_mismatch"
    elif any(f != (n == 0) for f, n in zip(header["finish"], counts)):
        result["reason"] = "stale_reference"
    elif (pose := visually_confirmed(net, pixels, cells, probs, shapes, counts, rgba)) is not None:
        trusted, boxes, votes = pose
        result.update(status="confirmed", cells=trusted, placements=boxes)
        if detail:
            result["pose_verified"] = True
            result["candidates"] = [dict(rect=r, anchors=[i for i,b in votes.items() if b==r],
                                         source="visual_pose") for r in boxes]
    elif (review := fragment_hypotheses(cells, probs, net.quality, pixels)) is None:
        result["reason"] = "blocked"
    else:
        proposed = cells.copy()
        for i in review:
            proposed[i] = "fragment"
        candidates = classify(net, rgba, proposed, shapes, counts, pixels, source=(image, header))
        if review:
            # Do not reserve a rejected obstruction as a tentative rectangle.
            candidates = [c for c in candidates if verified_pose(c, review, probs, net.quality)]
        chosen, reason, margin = resolve(proposed, shapes, counts, candidates, disputed=disputed)
        if review:
            if reason == "no_supported_layout" or ("blocked" in proposed and not reason):
                reason = "blocked"
            elif not reason and detail:
                result["verified_fragments"] = review
        result.update(reason=reason, margin=margin)
        if not reason:
            result.update(status="confirmed", cells=proposed, placements=sorted(c.rect for c in chosen))
    if detail:
        if result["reason"]:
            if result["reason"] in {"blocked", "cover_count_mismatch", "stale_reference"} and not candidates:
                # Classify the visible pieces even if another cell prevented
                # confirmation. A blocked square is not a usable anchor.
                candidates = classify(net, rgba, cells, shapes, counts, pixels, source=(image, header))
                if result["reason"] == "blocked":
                    chosen, reason, _ = resolve(cells, shapes, counts, candidates, disputed=disputed)
                    if reason in {"incomplete_silhouette", "fit_timeout"}:
                        result["reason"] = reason
            recovered = []
            if not chosen and result["reason"] in {"blocked", "no_supported_layout"}:
                recovered = recovery_plan(proposed, candidates, shapes, counts)
            result["preview"] = preview(cells, recovered, chosen, disputed, result["reason"])
            if valid_hud(header):
                check_tentative(net, result["preview"], pixels, cells, shapes, counts)
        if candidates:
            result["candidates"] = [vars(c) for c in sorted(candidates, key=lambda c: -c.score)]
        result["probabilities"] = probs.round(6).tolist()
        if net.quality is not None:
            result["quality"] = net.quality[:45].round(6).tolist()
            if net.floor_review:
                result["floor_review"] = net.floor_review
    result.update(neural_ms=round(net.neural_ms, 3), total_ms=round((perf_counter() - start) * 1000, 3))
    return result
