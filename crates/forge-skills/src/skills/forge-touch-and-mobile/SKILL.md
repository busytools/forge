---
name: forge-touch-and-mobile
description: "Checks the touch contract - 44px targets under pointer: coarse, no hover-only affordance, a visible door for every keyboard gesture, and Back closing every overlay. Use when a UI change ships to the Android client or the user says touch, mobile or Android. Not for the desktop-only layout, not for WCAG as a whole (forge-accessibility)."
---

# forge-touch-and-mobile

Not for the desktop-only layout, not for WCAG as a whole (forge-accessibility).

Board: the touch result in the ledger.

## Step 1

Check every finger-reached control at the pointer: coarse media query, not by width: a 44px target, at least 8px between targets, and an expanded hit area when the glyph is smaller.

writes: the target list.

## Step 2

Find hover-only and keyboard-only doors. Every control acknowledges a press with visible feedback, and every gesture keeps a visible control and never blocks the system Back gesture. For the phone-web platform layer (tap highlight, dynamic viewport units, 16px inputs, touch-action, overscroll, safe areas, theme-color) use forge-mobile-native.

writes: the findings.

## Step 3

Check each overlay is pushed onto history so Back closes it, focus moves in on open and returns on close, and safe areas keep controls clear of the notch and the gesture bar.

writes: the Back check.
