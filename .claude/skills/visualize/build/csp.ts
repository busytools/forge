/**
 * The page's one security policy. The build writes it into the HTML's meta
 * tag and the headless check asserts the page carries exactly this string.
 * `connect-src 'none'` is the control that keeps a page opened on a machine
 * running forge off the forge socket.
 */
export const CSP_POLICY =
  "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' data:; font-src 'self' data:; connect-src 'none'; base-uri 'none'; form-action 'none'";
