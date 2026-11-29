# Ray tracing

Ray tracing is **not implemented** in phase 0. No BVH builder, no title-memory
raw-address shader access, no `image_bvh*_intersect_ray` translation, no
ambient stand-in, no hardware/WARP verification, no claims about lighting.
`x2x-gpu`/`x2x-shader` are empty skeletons. No game shader data is included.

Target later (AGENTS.md; not implemented): title ray tracing structures; BVH
builder-style programs; `image_bvh64_intersect_ray`/`image_bvh_intersect_ray`
translation; reference ray/node test checked bit-for-bit on synthetic cases;
title memory directory 64 KiB; ambient stand-in; no fake complete lighting.
Reference `VIctory-7900XTX` documents its own partial ray-tracing work; that is
not parity proof for xbox2xbox. VIctory-NVIDIA-specific NVIDIA paths are not
mandatory.

Known simplifications are listed in [shortcuts.md](shortcuts.md).
