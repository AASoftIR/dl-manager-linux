const api = typeof browser !== "undefined" ? browser : chrome;
const $ = id => document.getElementById(id);
api.storage.local.get(["intercept", "minSizeMB"]).then(v => {
  $("intercept").checked = !!v.intercept;
  if (v.minSizeMB != null) $("minSizeMB").value = v.minSizeMB;
});
for (const id of ["intercept", "minSizeMB"]) {
  $(id).addEventListener("change", () => api.storage.local.set({
    intercept: $("intercept").checked, minSizeMB: Number($("minSizeMB").value) || 0,
  }));
}
