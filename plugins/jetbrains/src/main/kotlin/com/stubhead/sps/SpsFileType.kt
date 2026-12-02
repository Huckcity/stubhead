package com.stubhead.sps

import com.intellij.icons.AllIcons
import com.intellij.openapi.fileTypes.LanguageFileType
import javax.swing.Icon

object SpsFileType : LanguageFileType(SpsLanguage) {
    @JvmField
    val INSTANCE: SpsFileType = this

    override fun getName(): String = "SPSS Syntax"

    override fun getDescription(): String = "SPSS syntax script (.sps)"

    override fun getDefaultExtension(): String = "sps"

    override fun getIcon(): Icon = AllIcons.FileTypes.Text
}
