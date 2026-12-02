package com.stubhead.sps

import com.intellij.lexer.Lexer
import com.intellij.openapi.editor.DefaultLanguageHighlighterColors
import com.intellij.openapi.editor.HighlighterColors
import com.intellij.openapi.editor.colors.TextAttributesKey
import com.intellij.openapi.editor.colors.TextAttributesKey.createTextAttributesKey
import com.intellij.openapi.fileTypes.SyntaxHighlighter
import com.intellij.openapi.fileTypes.SyntaxHighlighterBase
import com.intellij.openapi.fileTypes.SyntaxHighlighterFactory
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile
import com.intellij.psi.TokenType
import com.intellij.psi.tree.IElementType

class SpsSyntaxHighlighter : SyntaxHighlighterBase() {
    override fun getHighlightingLexer(): Lexer = SpsLexer()

    override fun getTokenHighlights(tokenType: IElementType): Array<TextAttributesKey> =
        when (tokenType) {
            SpsTokenTypes.COMMAND -> COMMAND_KEYS
            SpsTokenTypes.SUBCOMMAND -> SUBCOMMAND_KEYS
            SpsTokenTypes.SYSTEM_VAR -> SYSTEM_VAR_KEYS
            SpsTokenTypes.STRING -> STRING_KEYS
            SpsTokenTypes.NUMBER -> NUMBER_KEYS
            SpsTokenTypes.COMMENT -> COMMENT_KEYS
            SpsTokenTypes.OPERATOR -> OPERATOR_KEYS
            SpsTokenTypes.DOT -> DOT_KEYS
            SpsTokenTypes.IDENTIFIER -> IDENTIFIER_KEYS
            TokenType.BAD_CHARACTER -> BAD_CHAR_KEYS
            else -> EMPTY_KEYS
        }

    companion object {
        val COMMAND: TextAttributesKey =
            createTextAttributesKey("SPS_COMMAND", DefaultLanguageHighlighterColors.KEYWORD)
        val SUBCOMMAND: TextAttributesKey =
            createTextAttributesKey("SPS_SUBCOMMAND", DefaultLanguageHighlighterColors.STATIC_METHOD)
        val SYSTEM_VAR: TextAttributesKey =
            createTextAttributesKey("SPS_SYSTEM_VAR", DefaultLanguageHighlighterColors.PREDEFINED_SYMBOL)
        val STRING: TextAttributesKey =
            createTextAttributesKey("SPS_STRING", DefaultLanguageHighlighterColors.STRING)
        val NUMBER: TextAttributesKey =
            createTextAttributesKey("SPS_NUMBER", DefaultLanguageHighlighterColors.NUMBER)
        val COMMENT: TextAttributesKey =
            createTextAttributesKey("SPS_COMMENT", DefaultLanguageHighlighterColors.LINE_COMMENT)
        val OPERATOR: TextAttributesKey =
            createTextAttributesKey("SPS_OPERATOR", DefaultLanguageHighlighterColors.OPERATION_SIGN)
        val DOT: TextAttributesKey =
            createTextAttributesKey("SPS_DOT", DefaultLanguageHighlighterColors.DOT)
        val IDENTIFIER: TextAttributesKey =
            createTextAttributesKey("SPS_IDENTIFIER", DefaultLanguageHighlighterColors.IDENTIFIER)
        val BAD_CHARACTER: TextAttributesKey =
            createTextAttributesKey("SPS_BAD_CHARACTER", HighlighterColors.BAD_CHARACTER)

        private val COMMAND_KEYS = arrayOf(COMMAND)
        private val SUBCOMMAND_KEYS = arrayOf(SUBCOMMAND)
        private val SYSTEM_VAR_KEYS = arrayOf(SYSTEM_VAR)
        private val STRING_KEYS = arrayOf(STRING)
        private val NUMBER_KEYS = arrayOf(NUMBER)
        private val COMMENT_KEYS = arrayOf(COMMENT)
        private val OPERATOR_KEYS = arrayOf(OPERATOR)
        private val DOT_KEYS = arrayOf(DOT)
        private val IDENTIFIER_KEYS = arrayOf(IDENTIFIER)
        private val BAD_CHAR_KEYS = arrayOf(BAD_CHARACTER)
        private val EMPTY_KEYS = emptyArray<TextAttributesKey>()
    }
}

class SpsSyntaxHighlighterFactory : SyntaxHighlighterFactory() {
    override fun getSyntaxHighlighter(project: Project?, virtualFile: VirtualFile?): SyntaxHighlighter =
        SpsSyntaxHighlighter()
}
