import { afterEach, describe, expect, it } from 'vitest';

import { DOC_PANEL_STATE, DOC_PANEL_TOKEN } from '../routes';
import {
  isLiveDocPanelState,
  isOwnDocPanelState,
  mintDocPanelToken,
  setLiveDocPanelToken,
} from './panel-owner';

function panelState(token: string): Record<string, unknown> {
  return { [DOC_PANEL_STATE]: true, [DOC_PANEL_TOKEN]: token };
}

describe('the document panel owner', () => {
  afterEach(() => {
    setLiveDocPanelToken(null);
  });

  /**
   * A constant token would let a pop onto an older marked entry pass as the
   * live panel: the shell would stop stepping over it and the viewer would
   * keep the panel open on its stale URL. Distinct mints are what tell the
   * live entry from every earlier one.
   */
  it('mints distinct non-empty tokens and only matches the live one', () => {
    const mints = Array.from({ length: 8 }, () => mintDocPanelToken());
    expect(
      mints.every((token) => token.length > 0),
      'every mint is a non-empty token',
    ).toBe(true);
    expect(new Set(mints).size, 'repeated mints never repeat').toBe(mints.length);

    const live = mintDocPanelToken();
    const older = mintDocPanelToken();
    setLiveDocPanelToken(live);

    expect(isOwnDocPanelState(panelState(live), live), 'the live entry is its own').toBe(true);
    expect(isLiveDocPanelState(panelState(live)), 'the live entry is live').toBe(true);
    expect(
      isOwnDocPanelState(panelState(live), older),
      'an older open does not own the live entry',
    ).toBe(false);
    expect(
      isLiveDocPanelState(panelState(older)),
      'an older marked entry is not the live panel',
    ).toBe(false);

    setLiveDocPanelToken(null);
    expect(isLiveDocPanelState(panelState(live)), 'a cleared owner matches nothing').toBe(false);
  });
});
