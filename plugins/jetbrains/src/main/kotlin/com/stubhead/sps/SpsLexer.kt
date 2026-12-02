package com.stubhead.sps

import com.intellij.lexer.LexerBase
import com.intellij.psi.TokenType
import com.intellij.psi.tree.IElementType

class SpsTokenType(debugName: String) : IElementType(debugName, SpsLanguage)

object SpsTokenTypes {
    val COMMAND: IElementType = SpsTokenType("COMMAND")
    val SUBCOMMAND: IElementType = SpsTokenType("SUBCOMMAND")
    val SYSTEM_VAR: IElementType = SpsTokenType("SYSTEM_VAR")
    val STRING: IElementType = SpsTokenType("STRING")
    val NUMBER: IElementType = SpsTokenType("NUMBER")
    val COMMENT: IElementType = SpsTokenType("COMMENT")
    val OPERATOR: IElementType = SpsTokenType("OPERATOR")
    val DOT: IElementType = SpsTokenType("DOT")
    val IDENTIFIER: IElementType = SpsTokenType("IDENTIFIER")
}

class SpsLexer : LexerBase() {
    private var buffer: CharSequence = ""
    private var startOffset: Int = 0
    private var endOffset: Int = 0
    private var tokenStart: Int = 0
    private var tokenEnd: Int = 0
    private var tokenType: IElementType? = null

    override fun start(buffer: CharSequence, startOffset: Int, endOffset: Int, initialState: Int) {
        this.buffer = buffer
        this.startOffset = startOffset
        this.endOffset = endOffset
        this.tokenStart = startOffset
        this.tokenEnd = startOffset
        this.tokenType = null
        advance()
    }

    override fun getState(): Int = 0

    override fun getTokenType(): IElementType? = tokenType

    override fun getTokenStart(): Int = tokenStart

    override fun getTokenEnd(): Int = tokenEnd

    override fun getBufferSequence(): CharSequence = buffer

    override fun getBufferEnd(): Int = endOffset

    override fun advance() {
        tokenStart = tokenEnd
        if (tokenStart >= endOffset) {
            tokenType = null
            return
        }

        val ch = buffer[tokenStart]

        // Whitespace
        if (ch.isWhitespace()) {
            var pos = tokenStart + 1
            while (pos < endOffset && buffer[pos].isWhitespace()) pos++
            tokenEnd = pos
            tokenType = TokenType.WHITE_SPACE
            return
        }

        // Block comment /* ... */
        if (ch == '/' && tokenStart + 1 < endOffset && buffer[tokenStart + 1] == '*') {
            var pos = tokenStart + 2
            while (pos + 1 < endOffset && !(buffer[pos] == '*' && buffer[pos + 1] == '/')) pos++
            tokenEnd = if (pos + 1 < endOffset) pos + 2 else endOffset
            tokenType = SpsTokenTypes.COMMENT
            return
        }

        // Line comment starting with * at start of line
        if (ch == '*' && isAtLineStart(tokenStart)) {
            var pos = tokenStart + 1
            while (pos < endOffset && buffer[pos] != '\n') pos++
            tokenEnd = pos
            tokenType = SpsTokenTypes.COMMENT
            return
        }

        // Quoted string ('...' or "...")
        if (ch == '\'' || ch == '"') {
            var pos = tokenStart + 1
            while (pos < endOffset) {
                if (buffer[pos] == ch) {
                    if (pos + 1 < endOffset && buffer[pos + 1] == ch) {
                        pos += 2
                        continue
                    }
                    pos++
                    break
                }
                if (buffer[pos] == '\n') break
                pos++
            }
            tokenEnd = pos
            tokenType = SpsTokenTypes.STRING
            return
        }

        // System variable ($CASENUM, $SYSMIS, etc.)
        if (ch == '$' && tokenStart + 1 < endOffset && buffer[tokenStart + 1].isLetter()) {
            var pos = tokenStart + 2
            while (pos < endOffset && (buffer[pos].isLetterOrDigit() || buffer[pos] == '_')) pos++
            tokenEnd = pos
            tokenType = SpsTokenTypes.SYSTEM_VAR
            return
        }

        // Numbers
        if (ch.isDigit()) {
            var pos = tokenStart + 1
            while (pos < endOffset && (buffer[pos].isDigit() || buffer[pos] == '.')) pos++
            if (pos < endOffset && (buffer[pos] == 'e' || buffer[pos] == 'E')) {
                pos++
                if (pos < endOffset && (buffer[pos] == '+' || buffer[pos] == '-')) pos++
                while (pos < endOffset && buffer[pos].isDigit()) pos++
            }
            tokenEnd = pos
            tokenType = SpsTokenTypes.NUMBER
            return
        }

        // Words (commands, subcommands, logical operators, identifiers)
        if (ch.isLetter() || ch == '_' || ch == '@') {
            var pos = tokenStart + 1
            while (pos < endOffset && (buffer[pos].isLetterOrDigit() || buffer[pos] == '_' || buffer[pos] == '-' || buffer[pos] == '.')) {
                // Stop before a trailing statement-terminating dot
                if (buffer[pos] == '.' && (pos + 1 >= endOffset || buffer[pos + 1].isWhitespace())) break
                pos++
            }
            val word = buffer.subSequence(tokenStart, pos).toString().uppercase()
            tokenEnd = pos
            tokenType = when {
                word in COMMANDS -> SpsTokenTypes.COMMAND
                word in SUBCOMMANDS -> SpsTokenTypes.SUBCOMMAND
                word in LOGICAL_OPERATORS -> SpsTokenTypes.OPERATOR
                else -> SpsTokenTypes.IDENTIFIER
            }
            return
        }

        // Statement terminator
        if (ch == '.') {
            tokenEnd = tokenStart + 1
            tokenType = SpsTokenTypes.DOT
            return
        }

        // Operators
        if (ch in "=+-*/<>~&|^/(),[]") {
            tokenEnd = tokenStart + 1
            tokenType = SpsTokenTypes.OPERATOR
            return
        }

        tokenEnd = tokenStart + 1
        tokenType = TokenType.BAD_CHARACTER
    }

    private fun isAtLineStart(offset: Int): Boolean {
        var i = offset - 1
        while (i >= startOffset) {
            val c = buffer[i]
            if (c == '\n' || c == '\r') return true
            if (!c.isWhitespace()) return false
            i--
        }
        return true
    }

    companion object {
        private val COMMANDS = setOf(
            "ADD", "AGGREGATE", "ANOVA", "APPLY", "AUTORECODE", "BEGIN", "BREAK",
            "CASESTOVARS", "CLEAR", "CLUSTER", "COMMENT", "COMPUTE", "CORRELATIONS",
            "COUNT", "COXREG", "CROSSTABS", "CSDESCRIPTIVES", "CTABLES", "DATA",
            "DATASET", "DEFINE", "DELETE", "DESCRIPTIVES", "DISPLAY", "DO", "DOCUMENT",
            "ECHO", "END", "EXAMINE", "EXECUTE", "EXPORT", "FACTOR", "FILE", "FILTER",
            "FLIP", "FORMAT", "FORMATS", "FREQUENCIES", "GET", "GLM", "GRAPH", "IF",
            "INCLUDE", "INPUT", "INSERT", "KEEP", "KEYED", "KM", "LEAVE", "LIST",
            "LOGISTIC", "LOOP", "MATCH", "MATRIX", "MEANS", "MERGE", "MISSING", "MIXED",
            "MRSETS", "NPAR", "NUMERIC", "OMS", "ONEWAY", "OUTPUT", "PARTIAL",
            "PRESERVE", "PRINT", "QUICK", "RECODE", "REG", "REGRESSION", "RELIABILITY",
            "RENAME", "RESTORE", "ROC", "SAVE", "SELECT", "SET", "SHOW", "SORT",
            "SPLIT", "STRING", "SUBTITLE", "T-TEST", "TEMPORARY", "TEST", "TITLE",
            "TREE", "UNIANOVA", "VALUE", "VARIABLE", "VECTOR", "WEIGHT", "WRITE", "XSAVE"
        )

        private val SUBCOMMANDS = setOf(
            "PCOMPUTE", "PPROPERTIES", "COMPARETEST", "SIGTEST", "MDGROUP", "MCGROUP",
            "VLABELS", "SLABELS", "CLABELS", "TABLE", "TABLES", "VARIABLES", "STATISTICS",
            "DEPENDENT", "METHOD", "CRITERIA", "MISSING", "PRINT", "PLOT", "SAVE", "TESTVAL"
        )

        private val LOGICAL_OPERATORS = setOf("AND", "OR", "NOT", "EQ", "NE", "LT", "LE", "GT", "GE")
    }
}
