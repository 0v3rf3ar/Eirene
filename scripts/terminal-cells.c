/* Decode a captured PTY stream with libvterm. */
#include <stdio.h>
#include <stdlib.h>
#include <vterm.h>

static void color(VTermColor value)
{
    if (VTERM_COLOR_IS_DEFAULT_FG(&value))
        fputs("default-fg", stdout);
    else if (VTERM_COLOR_IS_DEFAULT_BG(&value))
        fputs("default-bg", stdout);
    else if (VTERM_COLOR_IS_INDEXED(&value))
        printf("index:%u", value.indexed.idx);
    else
        printf("#%02x%02x%02x", value.rgb.red, value.rgb.green, value.rgb.blue);
}

static int prop(VTermProp property, VTermValue *value, void *user)
{
    if (property == VTERM_PROP_CURSORVISIBLE)
        *(int *)user = value->boolean;
    return 1;
}

int main(int argc, char **argv)
{
    if (argc < 4 || argc % 2 != 0)
        return 2;
    int rows = atoi(argv[1]);
    int cols = atoi(argv[2]);
    VTerm *term = vterm_new(rows, cols);
    if (!term)
        return 1;
    vterm_set_utf8(term, 1);
    VTermScreen *screen = vterm_obtain_screen(term);
    vterm_screen_enable_altscreen(screen, 1);
    int visible = 1;
    const VTermScreenCallbacks callbacks = {.settermprop = prop};
    vterm_screen_set_callbacks(screen, &callbacks, &visible);
    vterm_screen_reset(screen, 1);
    char input[8192];
    /* Each column count and byte count pair describes one PTY segment. */
    for (int arg = 2; arg < argc; arg += 2) {
        int width = atoi(argv[arg]);
        if (width != cols) {
            cols = width;
            vterm_set_size(term, rows, cols);
        }
        size_t remaining = strtoull(argv[arg + 1], NULL, 10);
        while (remaining > 0) {
            size_t requested = remaining < sizeof input ? remaining : sizeof input;
            size_t size = fread(input, 1, requested, stdin);
            if (size == 0) {
                vterm_free(term);
                return 1;
            }
            vterm_input_write(term, input, size);
            remaining -= size;
        }
    }

    VTermPos cursor;
    vterm_state_get_cursorpos(vterm_obtain_state(term), &cursor);
    printf("cursor\t%d\t%d\t%d\n", cursor.row, cursor.col, visible);
    for (int row = 0; row < rows; ++row) {
        for (int col = 0; col < cols; ++col) {
            VTermPos pos = {.row = row, .col = col};
            VTermScreenCell cell = {0};
            vterm_screen_get_cell(screen, pos, &cell);
            printf("%d\t%d\t%d\t", row, col, cell.width);
            if (!cell.chars[0])
                fputs("20", stdout);
            for (int i = 0; i < VTERM_MAX_CHARS_PER_CELL && cell.chars[i]; ++i)
                printf("%s%x", i ? "," : "", cell.chars[i]);
            putchar('\t');
            color(cell.fg);
            putchar('\t');
            color(cell.bg);
            printf("\t%u,%u,%u,%u,%u,%u,%u,%u\n", cell.attrs.bold,
                   cell.attrs.underline, cell.attrs.italic, cell.attrs.blink,
                   cell.attrs.reverse, cell.attrs.conceal, cell.attrs.strike,
                   cell.attrs.font);
        }
    }
    vterm_free(term);
    return 0;
}
