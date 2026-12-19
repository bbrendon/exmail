// One-shot hand-overs from the message commands to the settings pages they open (the page reads them when it mounts).

let newQuickStep = false;

export function requestNewQuickStep(): void {
  newQuickStep = true;
}

export function takeNewQuickStep(): boolean {
  const v = newQuickStep;
  newQuickStep = false;
  return v;
}
