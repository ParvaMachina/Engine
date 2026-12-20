# `tiny` map source

A 12x6 hand-written map source for the baker tests. The raster (`provinces.png`, 8-bit
grayscale, pixel value = province id) is

```
5 5 5 5 5 5 5 5 5 5 5 5      5 north_sea  water
1 1 1 2 2 2 8 8 3 3 4 4      1 alpha      land    (touches delta across the seam)
1 1 1 2 2 2 8 8 3 3 4 4      2 beta       land
1 6 1 2 2 2 8 8 3 3 4 4      3 gamma      land
1 1 1 2 2 2 8 8 3 3 4 4      4 delta      land
7 7 7 7 7 7 7 7 7 7 7 7      6 islet      land    (an enclave inside alpha)
                             7 ice        impassable
                             8 channel    water
```

Expected topology (derived by hand, asserted in `tests/bake.rs`):

- 16 bordering province pairs, one border polyline each (the islet's is a closed loop), 48 pixel edges.
- 2 override links: a beta-gamma strait (not a border) and a blocked alpha-beta border, so 17 graph links.
- alpha and delta are neighbours only across the horizontal seam.
