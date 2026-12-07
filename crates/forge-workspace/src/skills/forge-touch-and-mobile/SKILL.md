---
name: forge-touch-and-mobile
description: "Checks the touch contract - 44px targets under pointer: coarse, no hover-only affordance, a visible door for every keyboard gesture, and Back closing every overlay. Use when a UI change ships to the Android client or the user says touch, mobile or Android. Not for the desktop-only layout, not for WCAG as a whole (forge-accessibility)."
---

# forge-touch-and-mobile

Not for the desktop-only layout, not for WCAG as a whole (forge-accessibility).

Board: the touch result in the ledger.

## Step 1

Check every finger-reached control's target size.

writes: the target list.

## Step 2

Find hover-only and keyboard-only doors.

writes: the findings.

## Step 3

Check each overlay is pushed onto history.

writes: the Back check.
