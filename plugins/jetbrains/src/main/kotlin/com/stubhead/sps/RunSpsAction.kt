package com.stubhead.sps

import com.intellij.execution.configurations.GeneralCommandLine
import com.intellij.execution.process.CapturingProcessHandler
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.actionSystem.CommonDataKeys
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.progress.ProgressManager
import com.intellij.openapi.progress.Task
import com.intellij.openapi.project.Project
import java.io.File

class RunSpsAction : AnAction() {
    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val vFile = e.getData(CommonDataKeys.VIRTUAL_FILE)
        e.presentation.isEnabledAndVisible =
            vFile != null && vFile.extension.equals("sps", ignoreCase = true)
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        val vFile = e.getData(CommonDataKeys.VIRTUAL_FILE) ?: return

        FileDocumentManager.getInstance().saveAllDocuments()

        val binary = System.getenv("STUBHEAD_BIN")?.takeIf { it.isNotBlank() } ?: "stubhead"
        val scriptPath = vFile.path
        val workDir = vFile.parent?.path ?: project.basePath

        ProgressManager.getInstance().run(
            object : Task.Backgroundable(project, "Running ${vFile.name} with Stubhead", true) {
                override fun run(indicator: ProgressIndicator) {
                    indicator.isIndeterminate = true
                    val cmd = GeneralCommandLine(binary, "run", scriptPath, "--csv")
                    if (workDir != null) {
                        cmd.workDirectory = File(workDir)
                    }
                    try {
                        val output = CapturingProcessHandler(cmd).runProcess(120_000)
                        if (output.exitCode == 0) {
                            val preview = output.stdout
                                .lineSequence()
                                .take(12)
                                .joinToString("\n")
                                .ifBlank { "Run completed with no table output." }
                            notify(
                                project,
                                "Stubhead completed (${vFile.name})",
                                preview,
                                NotificationType.INFORMATION,
                            )
                        } else {
                            val err = output.stderr.trim().ifBlank { "Exit code ${output.exitCode}" }
                            notify(
                                project,
                                "Stubhead failed (${vFile.name})",
                                err,
                                NotificationType.ERROR,
                            )
                        }
                    } catch (ex: Exception) {
                        notify(
                            project,
                            "Stubhead could not be launched",
                            ex.message ?: "Ensure `stubhead` is on PATH or set STUBHEAD_BIN.",
                            NotificationType.ERROR,
                        )
                    }
                }
            }
        )
    }

    private fun notify(project: Project, title: String, content: String, type: NotificationType) {
        NotificationGroupManager.getInstance()
            .getNotificationGroup("Stubhead")
            .createNotification(title, content, type)
            .notify(project)
    }
}
