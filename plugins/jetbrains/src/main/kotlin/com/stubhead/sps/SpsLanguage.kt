package com.stubhead.sps

import com.intellij.lang.Language

object SpsLanguage : Language("SPSS Syntax") {
    private fun readResolve(): Any = SpsLanguage

    override fun getDisplayName(): String = "SPSS Syntax"

    override fun isCaseSensitive(): Boolean = false
}
