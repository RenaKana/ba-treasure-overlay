"""Small, rotation-equivariant classifier for exposed item fragments.

The input is always one visible crop + an on-screen item card. The label is
the anchor's relative offset inside that object, never a board coordinate.
A visual vote cannot reveal a tile or turn a covered tile into an anchor.
"""
import cv2
import numpy as np

SIDE = 16
MARGIN = 3  # Exclude seam and bevel as in the reader's floor samples.


def vector(tile):
    crop = tile[MARGIN:-MARGIN, MARGIN:-MARGIN].astype(np.float32) / 255
    small = cv2.resize(crop, (SIDE, SIDE), interpolation=cv2.INTER_AREA)
    light = cv2.cvtColor(crop, cv2.COLOR_RGB2GRAY)
    edge = np.abs(light - cv2.GaussianBlur(light, (7,7), 1.4))
    contrast = cv2.resize(edge,(SIDE,SIDE),interpolation=cv2.INTER_AREA)
    return np.dstack((small - 0.85*small.mean((0,1)), contrast*4.0))


def envelope(alpha):
    """Foreground reach along each axis, insensitive to stroke thickness."""
    return np.concatenate([cv2.resize(alpha.max(axis=axis)[None], (SIDE, 1),
                                      interpolation=cv2.INTER_AREA).ravel()
                           for axis in (0, 1)])


def turn(labels):
    w, h, x, y = np.asarray(labels, np.int32).T
    return np.stack((h, w, y, w-1-x), axis=1)


class PoseHead:
    """Nearest visual prototype in a compact, supervised pose vocabulary."""

    def __init__(self, path):
        with np.load(path, allow_pickle=False) as archive:
            self.center, self.projection, self.cards, self.parts = [
                np.float32(archive[name]) for name in ('center', 'projection', 'cards', 'parts')]
            self.reach = np.float32(archive['reach'])
            self.owner = np.intp(archive['owner'])
            labels = np.int32(archive['classes'])
            self.grey = np.float32(archive['grey'])
            grey = [np.int32(archive['grey_labels'])]
        for _ in range(3):
            grey.append(turn(grey[-1]))
        self.grey_labels = np.concatenate(grey)
        self.parameters = sum(x.size for x in (self.center, self.projection, self.cards, self.parts, self.grey, self.reach))
        self.norm = (self.parts ** 2).sum(1)
        self.sizes = np.sort(labels[:, :2], axis=1)
        rotations = [labels]
        for _ in range(3):
            rotations.append(turn(rotations[-1]))
        self.labels = np.concatenate(rotations)
        # Distinct orientations of a square that imply the same relative
        # placement are evidence for that one class, not a runner-up.
        _, self.category = np.unique(self.labels, axis=0, return_inverse=True)

    def encode(self, x):
        values = np.asarray(x, np.float32).reshape(-1, self.center.size)
        return (values - self.center) @ self.projection

    def knows_cards(self, pixels, shapes, counts):
        icons = self.encode([vector(v) for v in pixels[45:]])
        for icon, size, n in zip(icons,shapes,counts,strict=True):
            if not n:
                continue
            error = np.linalg.norm(self.cards-icon,axis=1)
            if not np.any((self.sizes == sorted(size)).all(axis=1) & (error[self.owner] <= CARD_LIMIT)):
                return False
        return True

    def scores(self, pixels, indices, shapes, counts, alpha=None):
        """Return best and alternate distances before any layout constraint."""
        if not indices:
            return {}
        cards = self.encode([vector(v) for v in pixels[45:]])
        distances = np.linalg.norm(self.cards[None] - cards[:, None], axis=2)
        # Rotate the query back into the training crop, not the current grid.
        if alpha is None:
            readings = np.stack([vector(pixels[i]) for i in indices])
            query = self.encode(np.stack([np.rot90(readings, -k, axes=(1,2)) for k in range(4)],axis=1))
            error = np.sum(query**2,axis=1)[:,None] + self.norm - 2*(query @ self.parts.T)
        else:
            query = np.stack([envelope(np.rot90(alpha[i],-k)) for i in indices for k in range(4)])
            error = np.mean((query[:,None] - self.reach[None])**2,axis=2)
        error = np.sqrt(np.maximum(0,error)).reshape(len(indices), -1)
        options = {i:[] for i in indices}
        for item, (size, count) in enumerate(zip(shapes,counts)):
            if not count:
                continue
            delta = distances[item][self.owner]
            compatible = (self.sizes == sorted(size)).all(axis=1)
            # A fragment must resemble its own *visible* card. Never select
            # a different item solely because it would fit at the board edge.
            keep = np.flatnonzero(np.tile(compatible & (delta <= CARD_LIMIT), 4))
            if not len(keep):
                continue
            for i, row in zip(indices, error, strict=True):
                k = keep[np.argmin(row[keep])]
                options[i].append((float(row[k]), (item, *map(int,self.labels[k]))))
                other = keep[self.category[keep] != self.category[k]]
                if len(other):
                    j = other[np.argmin(row[other])]
                    options[i].append((float(row[j]), (item, *map(int,self.labels[j]))))
        return {i:sorted(v)[:2] for i,v in options.items()}

    def grey_at(self, pixel):
        patch = vector(pixel)
        query = self.encode([np.rot90(patch, -k) for k in range(4)])
        err = np.linalg.norm(query[:, None] - self.grey[None], axis=2).ravel()
        k = int(err.argmin())
        return err[k], tuple(map(int, self.grey_labels[k]))

    def silhouettes(self, pixels, cells, shapes, probs, quality):
        """Verify an ambiguous end of a fully revealed, otherwise grey item.

        Never spend a cover, absorb a floor or complete a pair from one
        grey cell. Each possible correction needs its own positive reading,
        a visual match to the same corner/shape, and every other cell of the
        rectangle independently read as completed, before the tiling check.
        """
        if 'completed' not in cells or quality is None:
            return cells
        sizes = {tuple(sorted(s)) for s in shapes}
        repaired = cells.copy()
        for i, state in enumerate(cells):
            if state not in ('fragment','blocked'):
                continue
            # A blocked tile still needs both a positive quality reading
            # and a strong independent completed-class vote. A weak colour
            # reading may instead be checked against the *entire* object.
            weak = quality[i,2] < .20
            if state=='blocked' and (weak or probs[i,2] < .90):
                continue
            if weak and probs[i,2] <= max(probs[i,0], probs[i,1], probs[i,4]):
                continue
            error, (w,h,dx,dy) = self.grey_at(pixels[i])
            x,y = i%9-dx,i//9-dy
            if ((min(w,h),max(w,h)) not in sizes or w*h<3 or x<0 or y<0
                    or x+w>9 or y+h>5):
                continue
            strict = PART_LIMIT / 4
            if error > (strict if weak or state=='blocked' else PART_LIMIT):
                continue
            others = [(9*b+a, (w,h,a-x,b-y)) for b in range(y,y+h)
                      for a in range(x,x+w) if 9*b+a != i]
            if any(cells[j] != 'completed' for j,_ in others):
                continue
            if weak:
                # Every other cell must independently match the very same
                # rectangle, down to its own relative offset. A completion
                # indicator or a convenient gap alone cannot repair a tile.
                votes = ((expected, self.grey_at(pixels[j])) for j,expected in others)
                if any(cost > strict or label != expected for expected,(cost,label) in votes):
                    continue
            repaired[i] = 'completed'
        return repaired

    def propose(self, pixels, cells, shapes, counts, alpha, warnings=()):
        """Only a direct, unambiguous visual match can propose a footprint."""
        ids = [i for i, state in enumerate(cells) if state == 'fragment']
        votes = self.scores(pixels, ids, shapes, counts)
        placed = {}
        for i, choices in votes.items():
            if not choices:
                continue
            error, (slot, w, h, dx, dy) = choices[0]
            limit = PART_LIMIT / 4 if i in warnings else PART_LIMIT
            if error > limit:
                continue
            if len(choices)>1 and error >= choices[1][0]*RATIO:
                # For a slender strip crossing a watermark, compare how far
                # the segmented foreground extends toward the cell edges.
                # It must strongly corroborate the same label, never change
                # the winner or overrule an obstruction.
                if i in warnings or min(w,h)!=1 or error>PART_LIMIT/2:
                    continue
                second = self.scores(pixels,[i],shapes,counts,alpha)[i]
                if (len(second)<2 or second[0][1]!=choices[0][1] or
                        second[0][0] >= REACH_LIMIT or second[0][0]*2 >= second[1][0]):
                    continue
            # An almost flat or blank tile has no identifiable contour.
            spread = np.linalg.norm(vector(pixels[i]).std((0,1))) / 2
            if spread < MIN_SPREAD:
                continue
            x, y = i % 9 - dx, i // 9 - dy
            if not (0 <= x <= 9-w and 0 <= y <= 5-h):
                continue
            placed[i] = (slot, x, y, w, h)
        return placed


# Normalized RMS in the projected feature space, not RGB pixel counts.
# Selected against the next *different placement* with the entire episode's
# prototypes excluded. Weak, flat or out-of-domain fragments use the original
# general matcher; no event, absolute position or inventory prior is learned.
CARD_LIMIT = .055
PART_LIMIT = .065
RATIO = .70
MIN_SPREAD = .015
REACH_LIMIT = .08  # RMS of the normalized foreground projections
