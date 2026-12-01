const licenceField = document.getElementById("licence-key");
const feedback = document.getElementById("licence-feedback");
const copyButton = document.getElementById("copy-licence");
const downloadButton = document.getElementById("download-licence");

copyButton.addEventListener("click", async () => {
  copyButton.disabled = true;
  copyButton.setAttribute("aria-busy", "true");
  try {
    await navigator.clipboard.writeText(licenceField.value);
    feedback.textContent = "Key copied.";
  } catch {
    licenceField.focus();
    licenceField.select();
    feedback.textContent = "Key selected — copy it from the field above.";
  } finally {
    copyButton.disabled = false;
    copyButton.removeAttribute("aria-busy");
  }
});

downloadButton.addEventListener("click", () => {
  const file = new Blob([`${licenceField.value}\n`], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = "stubhead.licence";
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  feedback.textContent = "Licence file downloaded.";
});
