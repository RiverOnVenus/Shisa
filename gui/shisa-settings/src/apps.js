export async function readApps(invoke) {
  const [installed, protectedList] = await Promise.all([
    invoke("list_installed"),
    invoke("list_apps"),
  ]);
  const rows = installed.map(([id, name, icon]) => ({ id, name: name || id, icon }));
  for (const [id, state] of applyProtection(rows, protectedList)) {
    rows.push({ id, name: id, icon: "", ...state });
  }
  return rows;
}

export function applyProtection(rows, protectedList) {
  const byId = new Map();
  for (const [id, unlocked, paths, effective] of protectedList) {
    byId.set(id, { protected: true, unlocked, paths, effective });
  }
  for (const row of rows) {
    const state = byId.get(row.id);
    Object.assign(row, state ?? { protected: false, unlocked: false, paths: [], effective: [] });
    byId.delete(row.id);
  }
  return byId;
}
