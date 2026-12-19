/** The product name the server filled into index.html (`[webmail] product_name`). */
export function productName(doc: Document | undefined = globalThis.document): string {
  const v = doc?.querySelector('meta[name="application-name"]')?.getAttribute('content')?.trim();
  return v && v !== '__PRODUCT_NAME__' ? v : 'Mail';
}
