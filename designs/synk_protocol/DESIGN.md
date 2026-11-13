---
name: Synk Protocol
colors:
  surface: '#0f131c'
  surface-dim: '#0f131c'
  surface-bright: '#353942'
  surface-container-lowest: '#0a0e16'
  surface-container-low: '#181c24'
  surface-container: '#1c2028'
  surface-container-high: '#262a33'
  surface-container-highest: '#31353e'
  on-surface: '#dfe2ee'
  on-surface-variant: '#bcc9cd'
  inverse-surface: '#dfe2ee'
  inverse-on-surface: '#2c3039'
  outline: '#869397'
  outline-variant: '#3d494c'
  surface-tint: '#4cd7f6'
  primary: '#4cd7f6'
  on-primary: '#003640'
  primary-container: '#06b6d4'
  on-primary-container: '#00424f'
  inverse-primary: '#00687a'
  secondary: '#adc6ff'
  on-secondary: '#002e6a'
  secondary-container: '#0566d9'
  on-secondary-container: '#e6ecff'
  tertiary: '#4edea3'
  on-tertiary: '#003824'
  tertiary-container: '#1bbd85'
  on-tertiary-container: '#00452e'
  error: '#ffb4ab'
  on-error: '#690005'
  error-container: '#93000a'
  on-error-container: '#ffdad6'
  primary-fixed: '#acedff'
  primary-fixed-dim: '#4cd7f6'
  on-primary-fixed: '#001f26'
  on-primary-fixed-variant: '#004e5c'
  secondary-fixed: '#d8e2ff'
  secondary-fixed-dim: '#adc6ff'
  on-secondary-fixed: '#001a42'
  on-secondary-fixed-variant: '#004395'
  tertiary-fixed: '#6ffbbe'
  tertiary-fixed-dim: '#4edea3'
  on-tertiary-fixed: '#002113'
  on-tertiary-fixed-variant: '#005236'
  background: '#0f131c'
  on-background: '#dfe2ee'
  surface-variant: '#31353e'
typography:
  headline-xl:
    fontFamily: Inter
    fontSize: 48px
    fontWeight: '700'
    lineHeight: 56px
    letterSpacing: -0.03em
  headline-xl-mobile:
    fontFamily: Inter
    fontSize: 32px
    fontWeight: '700'
    lineHeight: 40px
    letterSpacing: -0.02em
  headline-lg:
    fontFamily: Inter
    fontSize: 32px
    fontWeight: '600'
    lineHeight: 40px
    letterSpacing: -0.02em
  headline-lg-mobile:
    fontFamily: Inter
    fontSize: 24px
    fontWeight: '600'
    lineHeight: 32px
    letterSpacing: -0.015em
  headline-md:
    fontFamily: Inter
    fontSize: 24px
    fontWeight: '600'
    lineHeight: 32px
    letterSpacing: -0.015em
  headline-sm:
    fontFamily: Inter
    fontSize: 18px
    fontWeight: '600'
    lineHeight: 26px
    letterSpacing: -0.01em
  body-lg:
    fontFamily: Inter
    fontSize: 16px
    fontWeight: '400'
    lineHeight: 24px
    letterSpacing: -0.005em
  body-md:
    fontFamily: Inter
    fontSize: 14px
    fontWeight: '400'
    lineHeight: 20px
    letterSpacing: 0em
  body-sm:
    fontFamily: Inter
    fontSize: 12px
    fontWeight: '400'
    lineHeight: 16px
    letterSpacing: 0em
  label-telemetry:
    fontFamily: JetBrains Mono
    fontSize: 13px
    fontWeight: '500'
    lineHeight: 16px
    letterSpacing: 0.02em
  label-code:
    fontFamily: JetBrains Mono
    fontSize: 11px
    fontWeight: '400'
    lineHeight: 14px
    letterSpacing: 0.04em
  badge-label:
    fontFamily: Inter
    fontSize: 11px
    fontWeight: '600'
    lineHeight: 12px
    letterSpacing: 0.04em
rounded:
  sm: 0.25rem
  DEFAULT: 0.5rem
  md: 0.75rem
  lg: 1rem
  xl: 1.5rem
  full: 9999px
spacing:
  gutter: 1rem
  gutter-desktop: 1.5rem
  margin: 1rem
  margin-desktop: 2.5rem
  space-xs: 0.25rem
  space-sm: 0.5rem
  space-md: 1rem
  space-lg: 1.5rem
  space-xl: 2.5rem
---

## Brand & Style

This design system establishes a high-performance, cyber-minimalist aesthetic tailored for decentralized synchronization, zero-knowledge peer-to-peer data distribution, and hyper-local mesh file relays. 

### Brand Personality & Emotional Impact
- **Sovereign & Secure:** Uncompromising cryptographic integrity, zero-middleman architecture, and zero-knowledge privacy.
- **Hyperspeed & Precision:** Interfaces must mirror the tactile responsiveness of raw hardware telemetry—instant feedback, deterministic status reports, and fluid protocol handshakes.
- **Architectural Clarity:** Removing decorative ambiguity in favor of technical legibility. Complex peer topographies, swarm statistics, and chunk hashes are rendered with effortless visual hierarchy.

### Design Aesthetic: Cyber-Minimalism & Telemetric Glass
The aesthetic blends industrial telemetric instruments with ambient dark surfaces. Deep zinc and slate layers form a low-glare backdrop against which electric signal cyan and peer-mesh emerald project active network states. Micro-surfaces use subtle glassmorphic blurs with hairline specular borders to simulate dense, machined digital layers without visual weight.

## Colors

The palette operates in strict dark mode by default, engineered to conserve display energy, eliminate eye strain during multi-gigabyte transfers, and maximize contrast for signal indicators.

### Functional Palette Structure
- **Canvas Base (`#0B0F17`):** The foundational substrate representing idle space and outer bounds.
- **Surface Elevation 1 (`#131B2E`):** Shell navigations, master sidebars, and structural container wells.
- **Surface Elevation 2 (`#1E293B`):** Interactive cards, transfer nodes, chunk progress tracks, and modal dialogues.
- **Surface Elevation 3 (`#334155`):** Subtle dividers, hairline component borders, and hovered surface states.

### Signal & State Architecture
- **Primary Electric Cyan (`#06B6D4`):** Real-time activity, live peer synchronization pulses, active progress indicators, and key user actions.
- **Secondary Protocol Blue (`#3B82F6`):** Handshakes, discovery queries, LAN peers, and bulk data transmission streams.
- **Mesh Emerald (`#10B981`):** Verified chunks, cryptographic SHA-256 validation passes, encrypted pipe health, and completion confirmations.
- **Alert & Anomaly Red (`#F43F5E`):** Dropped connections, packet collisions, broken swarms, and checksum mismatches.
- **Staging Amber (`#F59E0B`):** Throttled relays, NAT traversal retries, and passive background peers.

## Typography

The typographic hierarchy implements a high-density, dual-engine strategy: `Inter` for natural language interface elements, system commands, and structural hierarchy; and `JetBrains Mono` for live bitrates, chunk coordinates, cryptographic hashes, peer IPs, and protocol states.

### Typographic Principles
- **Tabular Alignment:** All numerical outputs, speeds (e.g., `48.2 MB/s`), peer tallies (`12/16`), and timestamps leverage tabular numbers (`font-variant-numeric: tabular-nums`) within `JetBrains Mono` to prevent layout jitter during microsecond state refreshes.
- **Tight Optical Tracking:** Headings use negative letter-spacing for a modern, compact industrial appearance. Telemetry tags use slightly positive tracking to ensure instant scanning under critical alert conditions.
- **Hierarchical Restraint:** Minimize font weight shifts; contrast is established through color luminosity (from high-contrast white `#F8FAFC` down to muted slate `#64748B`) rather than aggressive bold variations.

## Layout & Spacing

The layout operates on a strict 4px base modular unit, optimizing screen real estate for continuous multi-channel transfers and node telemetry.

### Grid & Responsive Behavior
- **Desktop (>= 1024px):** 12-column dynamic fluid grid with a fixed left technical panel (280px) for active daemon diagnostics, `gutter-desktop` (1.5rem / 24px), and `margin-desktop` (2.5rem / 40px).
- **Tablet (768px - 1023px):** 8-column layout. The network telemetry rail shifts into a persistent bottom drawer or top collapsible ticker. Gutter is set to `1rem` (16px).
- **Mobile (< 768px):** Single-column stacked stream. Side-by-side node metrics collapse into horizontally scrolling telemetry carousels or compact multi-metric pills. Gutter and margin scale to `1rem` (16px).

### Spacing Rhythm
- **Component Padding:** Standard interactive surfaces use `space-md` (16px) internally, collapsing to `space-sm` (8px) for low-footprint list elements and dense chunk-stream viewports.
- **Element Separations:** Maintain tight structural cohesion (`space-xs` to `space-sm`) between telemetry keys and their values to enforce mental grouping.

## Elevation & Depth

This system intentionally eliminates traditional dropped shadows, replacing them with translucent physical overlays, luminous refraction, and chromatic glow effects.

### Ambient Depth Stack
- **Surface Layer 0 (Substrate):** Solid deep background `#0B0F17`.
- **Surface Layer 1 (Vessels & Panels):** `#131B2E` with 70% opacity and an active `backdrop-filter: blur(16px)`. Border: 1px solid `rgba(255, 255, 255, 0.05)`.
- **Surface Layer 2 (Active Cards & Overlays):** `#1E293B` at 85% opacity, `backdrop-filter: blur(24px)`. Border: 1px solid `rgba(6, 182, 212, 0.15)`.

### Specular & Chromatic Highlights
- **Active Transmission Glow:** Components actively sending or receiving data project a directional, extra-diffused perimeter glow: `box-shadow: 0 0 24px -4px rgba(6, 182, 212, 0.15)`.
- **Critical Verification Pulse:** Completed cryptographic validation events produce an ephemeral edge illumination in Mesh Emerald: `box-shadow: 0 0 16px -2px rgba(16, 185, 129, 0.25)`.
- **Ghost Outlines:** Inactive containers rely exclusively on high-precision 1px borders in `rgba(255, 255, 255, 0.07)` to establish geometry without artificial drop shadows.

## Shapes

The geometric visual language balances high-tech precision with ergonomic softness. A calibrated corner radius of `roundedness: 2` (0.5rem / 8px for standard components) prevents the harshness of sharp brutalism while sustaining a disciplined, tactical atmosphere.

### Radius System
- **Base Surfaces & Cards (`rounded`, 8px):** Transfer queue cards, preview containers, settings panels, and context menus.
- **Structural Groups (`rounded-lg`, 16px):** Outer viewport frames, floating modal containers, and global dropzone boundaries.
- **Micro Telemetry Badges & Buttons (`rounded-full`, 9999px):** Node indicators, state pills, action triggers, protocol mode switchers, and seed counter tags.

## Components

### Buttons & Interaction Triggers
- **Primary Transfer Trigger:** Pill-shaped (`rounded-full`), Electric Cyan solid fill (`#06B6D4`), typography in bold dark slate (`#0B0F17`). On hover: saturation increases with an ambient cyan glow (`0 0 16px rgba(6, 182, 212, 0.4)`).
- **Secondary Protocol Action:** Frosted surface (`rgba(255, 255, 255, 0.05)`), border `1px solid rgba(255, 255, 255, 0.12)`, text `#F8FAFC`. On hover: border promotes to `#3B82F6` and text to `#38BDF8`.
- **Icon Telemetry Buttons:** Minimalist circular or rounded square toggles with a micro-inset background (`#131B2E`) and subtle 1px border.

### Status Chips & Telemetry Badges
- **Pill Badges:** Completely rounded (`rounded-full`), height of 22px, padding of `0 10px`. 
- **Active LAN Peer Badge:** Translucent cyan background (`rgba(6, 182, 212, 0.12)`), text `#06B6D4`, flanked by a live pulsing 6px radial dot.
- **Verified Integrity Badge:** Translucent emerald background (`rgba(16, 185, 129, 0.12)`), text `#10B981`.

### Data Transfer Cards & Chunk Progress Bars
- **Transfer Item Card:** Encased in Layer 2 glass (`#1E293B`, 80% opacity, 1px border). Contains file avatar, transfer velocity metrics (`MB/s`), remaining time calculations, and an expandable peer list.
- **Chunk Stream Matrix / Progress Bar:** Custom segmented track (height 6px or 12px matrix mode). Unallocated chunks render in `rgba(255, 255, 255, 0.06)`; active transferring chunks pulse with a moving Electric Cyan shimmer; verified chunks snap immediately to solid Mesh Emerald (`#10B981`).

### Lists & Peer Tables
- **Peer Directory Rows:** Monospaced IP/Peer ID representations paired with geographic flags or local subnet markers. Alternating rows rely on clean hover transitions (`rgba(255, 255, 255, 0.03)`) without hard visual zebra striping.
- **Metrics Readout:** Inline two-tier data structures: small uppercase muted labels (`UP SPEED`, `DOWN SPEED`, `PEERS`) directly over vibrant tabular numerals.

### Form Inputs & Dropzones
- **Cryptographic Hash / Key Input:** Dark inset surface (`#0B0F17`) with a 1px border in `#334155`. Displays inputs using `JetBrains Mono`. Focus state: border lights up to `#06B6D4` with an inner-glow specular highlight.
- **P2P Dropzone Target:** High-contrast dashed border (`rgba(6, 182, 212, 0.4)`) across an expansive container that activates a ripple-wave background distortion on file drag-over events.

### Checkboxes & Toggle Switches
- **Switches:** Pill tracks with a dark slate core. Active state shifts the thumb smoothly to `#06B6D4` with a dynamic trail effect.
- **Checkboxes:** Square with 4px corner radius; verified states display a cyan border and checkmark on a deep zinc fill.