export type Doc = { id: string; title?: string };

export async function load(url: string): Promise<Doc> {
  const response = await fetch(url);
  const body = await response.json();
  return body.document;
}

export function title(doc: Doc): string {
  return doc.title!.trim();
}
