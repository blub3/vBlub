/*
 * Draws with OpenGL what games of 1999 to 2004 use, and compares the pixels with
 * what OpenGL demands. For Mac OS X as a guest, to test the model of the card with
 * Apple's and ATI's software:
 *
 *     gcc -std=c99 -O1 opengl.c -o opengl -framework GLUT -framework OpenGL
 *     ./opengl [stay]
 *
 * Each test has a tile in the window, from the lower left. It prints a line per
 * test and ends with the number of failures. With "stay", the window stays open.
 */
#include <GLUT/glut.h>
#include <OpenGL/gl.h>
#include <OpenGL/glext.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { TILE = 64, COLUMNS = 8, ROWS = 4 };

static int number, column_x, row_y, failures, faults, stays;
static const char *name;

static int has(const char *extension) {
    const char *all = (const char *)glGetString(GL_EXTENSIONS);
    size_t length = strlen(extension);
    while (all && (all = strstr(all, extension))) {
        if (all[length] == ' ' || !all[length]) return 1;
        all += length;
    }
    return 0;
}

/* Everything as OpenGL starts, a tile as the whole view, and coordinates in pixels */
static void begin(const char *what) {
    name = what;
    faults = 0;
    column_x = number % COLUMNS * TILE;
    row_y = number / COLUMNS * TILE;
    number++;
    glPushAttrib(GL_ALL_ATTRIB_BITS);
    glPushClientAttrib(GL_CLIENT_ALL_ATTRIB_BITS);
    glViewport(column_x, row_y, TILE, TILE);
    glScissor(column_x, row_y, TILE, TILE);
    glEnable(GL_SCISSOR_TEST);
    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    glOrtho(0, TILE, 0, TILE, 0, -1);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();
    glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
    glPixelStorei(GL_PACK_ALIGNMENT, 1);
    glClearColor(0, 0, 0, 0);
    glClearDepth(1);
    glClearStencil(0);
    glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
    glDisable(GL_DITHER);
}

static void fault(const char *what, long is, long expected) {
    if (faults++ < 3) printf("    %s, %s: %ld, not %ld\n", name, what, is, expected);
}

static void end(void) {
    GLenum error = glGetError();
    if (error) fault("OpenGL's error", error, 0);
    glPopClientAttrib();
    glPopAttrib();
    printf("%-24s %s\n", name, faults ? "WRONG" : "ok");
    fflush(stdout);
    failures += faults != 0;
}

static void skip(const char *what) {
    printf("%-24s not offered\n", what);
}

/* The color at a place of the tile as 0xrrggbb, each component within `most` */
static void expect(int x, int y, unsigned color, int most) {
    unsigned char seen[4];
    char what[80];
    int n, is_wrong = 0;
    glReadPixels(column_x + x, row_y + y, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, seen);
    for (n = 0; n < 3; n++) {
        int wanted = color >> (16 - n * 8) & 0xff;
        is_wrong |= abs(seen[n] - wanted) > most;
    }
    if (!is_wrong) return;
    sprintf(what, "%d %d: %02x%02x%02x, not %06x; first", x, y, seen[0], seen[1], seen[2], color);
    fault(what, seen[0], color >> 16);
}

static void color(unsigned rgb) {
    glColor3ub(rgb >> 16, rgb >> 8, rgb);
}

/* Texture coordinates from 0 to s and t */
static void quad(float x0, float y0, float x1, float y1, float z, float s, float t) {
    glBegin(GL_QUADS);
    glTexCoord2f(0, 0); glVertex3f(x0, y0, z);
    glTexCoord2f(s, 0); glVertex3f(x1, y0, z);
    glTexCoord2f(s, t); glVertex3f(x1, y1, z);
    glTexCoord2f(0, t); glVertex3f(x0, y1, z);
    glEnd();
}

static void parameters(GLenum target, GLint minify, GLint magnify, GLint wrap) {
    glTexParameteri(target, GL_TEXTURE_MIN_FILTER, minify);
    glTexParameteri(target, GL_TEXTURE_MAG_FILTER, magnify);
    glTexParameteri(target, GL_TEXTURE_WRAP_S, wrap);
    glTexParameteri(target, GL_TEXTURE_WRAP_T, wrap);
}

/* A picture of one color */
static void plain(GLenum target, int level, int size, unsigned rgb) {
    unsigned char *pixels = malloc(size * size * 3);
    int n;
    for (n = 0; n < size * size; n++) {
        pixels[n * 3] = rgb >> 16;
        pixels[n * 3 + 1] = rgb >> 8;
        pixels[n * 3 + 2] = rgb;
    }
    glTexImage2D(target, level, GL_RGB8, size, size, 0, GL_RGB, GL_UNSIGNED_BYTE, pixels);
    free(pixels);
}

static GLuint texture(GLenum target) {
    GLuint made;
    glGenTextures(1, &made);
    glBindTexture(target, made);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE);
    glEnable(target);
    return made;
}

static void several_textures(void) {
    static const unsigned colors[4] = {0xffff80, 0x80ffff, 0xff80ff, 0xc0c0c0};
    GLuint made[4];
    GLint units;
    int n;
    glGetIntegerv(GL_MAX_TEXTURE_UNITS, &units);
    if (units < 4) { skip("several textures"); return; }
    begin("several textures");
    for (n = 0; n < 4; n++) {
        glActiveTextureARB(GL_TEXTURE0_ARB + n);
        made[n] = texture(GL_TEXTURE_2D);
        plain(GL_TEXTURE_2D, 0, 4, colors[n]);
        parameters(GL_TEXTURE_2D, GL_NEAREST, GL_NEAREST, GL_REPEAT);
        glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_MODULATE);
    }
    color(0xffffff);
    quad(0, 0, 64, 64, 0, 1, 1);
    expect(32, 32, 0x606060, 3); /* 0.5 * 0.75 in each component */
    for (n = 3; n >= 0; n--) {
        glActiveTextureARB(GL_TEXTURE0_ARB + n);
        glDisable(GL_TEXTURE_2D);
        glDeleteTextures(1, &made[n]);
    }
    end();
}

static unsigned level_color(int level) {
    return (level * 24 + 10) * 0x010101u;
}

static void levels(void) {
    GLuint made;
    int n, scale;
    begin("levels of textures");
    made = texture(GL_TEXTURE_2D);
    for (n = 0; n <= 9; n++) plain(GL_TEXTURE_2D, n, 512 >> n, level_color(n));
    parameters(GL_TEXTURE_2D, GL_NEAREST_MIPMAP_NEAREST, GL_NEAREST, GL_REPEAT);
    for (n = 0, scale = 1; n < 4; n++, scale *= 2) {
        float far = scale * 64 / 512.0f;
        quad(0, 0, 64, 64, 0, far, far);
        expect(32, 32, level_color(n), 1);
    }
    if (has("GL_EXT_texture_lod_bias")) {
        glTexEnvf(GL_TEXTURE_FILTER_CONTROL_EXT, GL_TEXTURE_LOD_BIAS_EXT, 2);
        quad(0, 0, 64, 64, 0, 0.25f, 0.25f);
        expect(32, 32, level_color(3), 1);
        glTexEnvf(GL_TEXTURE_FILTER_CONTROL_EXT, GL_TEXTURE_LOD_BIAS_EXT, 0);
    }
    if (has("GL_EXT_texture_filter_anisotropic")) {
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR_MIPMAP_LINEAR);
        quad(0, 0, 32, 64, 0, 0.0625f, 1);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAX_ANISOTROPY_EXT, 8);
        quad(32, 0, 64, 64, 0, 0.0625f, 1);
        expect(16, 32, level_color(3), 6);
        expect(48, 32, level_color(0), 12);
    }
    glDeleteTextures(1, &made);
    end();
}

/* Blocks of 4 by 4 pixels: two colors with 5, 6 and 5 bits, and 2 bits per pixel */
static void compressed_textures(void) {
    /* Red and blue; the lines have the first, the second, and both mixes. */
    static const unsigned char color_block[8] = {0x00, 0xf8, 0x1f, 0x00, 0x00, 0x55, 0xaa, 0xff};
    static const float border[4] = {0.2f, 0.4f, 0.8f, 1};
    unsigned char dxt5[16] = {255, 0, 0, 0, 0, 0, 0, 0};
    GLuint made;
    if (!has("GL_EXT_texture_compression_s3tc")) { skip("compressed textures"); return; }
    begin("compressed textures");
    made = texture(GL_TEXTURE_2D);
    parameters(GL_TEXTURE_2D, GL_NEAREST, GL_NEAREST, GL_REPEAT);
    glCompressedTexImage2DARB(GL_TEXTURE_2D, 0, GL_COMPRESSED_RGB_S3TC_DXT1_EXT, 4, 4, 0, 8, color_block);
    quad(0, 0, 32, 64, 0, 1, 1);
    memcpy(dxt5 + 8, color_block, 8);
    glCompressedTexImage2DARB(GL_TEXTURE_2D, 0, GL_COMPRESSED_RGBA_S3TC_DXT5_EXT, 4, 4, 0, 16, dxt5);
    quad(32, 0, 64, 64, 0, 1, 1);
    expect(8, 8, 0xff0000, 1);
    expect(8, 24, 0x0000ff, 1);
    expect(8, 40, 0xaa0055, 3);
    expect(8, 56, 0x5500aa, 3);
    expect(40, 8, 0xff0000, 1);
    expect(40, 56, 0x5500aa, 3);
    /* The border of a compressed texture */
    glTexParameterfv(GL_TEXTURE_2D, GL_TEXTURE_BORDER_COLOR, border);
    parameters(GL_TEXTURE_2D, GL_NEAREST, GL_NEAREST, GL_CLAMP_TO_BORDER);
    glBegin(GL_QUADS);
    glTexCoord2f(2, 2);
    glVertex2f(56, 0); glVertex2f(64, 0); glVertex2f(64, 64); glVertex2f(56, 64);
    glEnd();
    expect(60, 32, 0x3366cc, 1);
    glDeleteTextures(1, &made);
    end();
}

static void visible_pixels(void) {
    GLuint queries[3], seen = 0, ready = 0;
    int n;
    if (!has("GL_ARB_occlusion_query")) { skip("visible pixels"); return; }
    begin("visible pixels");
    glGenQueriesARB(3, queries);
    glEnable(GL_DEPTH_TEST);
    color(0xff0000);
    glBeginQueryARB(GL_SAMPLES_PASSED_ARB, queries[0]);
    quad(0, 0, 40, 64, 0.5f, 0, 0);
    glEndQueryARB(GL_SAMPLES_PASSED_ARB);
    glGetQueryObjectuivARB(queries[0], GL_QUERY_RESULT_ARB, &seen);
    if (seen != 40 * 64) fault("all", seen, 40 * 64);
    color(0x00ff00);
    glBeginQueryARB(GL_SAMPLES_PASSED_ARB, queries[1]);
    quad(8, 8, 32, 32, 0.75f, 0, 0);
    glEndQueryARB(GL_SAMPLES_PASSED_ARB);
    /* Draws in between do not count. */
    quad(56, 56, 64, 64, 0.1f, 0, 0);
    glBeginQueryARB(GL_SAMPLES_PASSED_ARB, queries[2]);
    quad(30, 0, 50, 10, 0.75f, 0, 0);
    quad(0, 0, 5, 5, 0.25f, 0, 0);
    glEndQueryARB(GL_SAMPLES_PASSED_ARB);
    glFlush();
    /* Like games, which ask again and again */
    for (n = 0; n < 10000000 && !ready; n++)
        glGetQueryObjectuivARB(queries[2], GL_QUERY_RESULT_AVAILABLE_ARB, &ready);
    if (!ready) fault("answers", 0, 1);
    glGetQueryObjectuivARB(queries[1], GL_QUERY_RESULT_ARB, &seen);
    if (seen != 0) fault("behind", seen, 0);
    glGetQueryObjectuivARB(queries[2], GL_QUERY_RESULT_ARB, &seen);
    if (seen != 125) fault("in part", seen, 125);
    glDeleteQueriesARB(3, queries);
    end();
}

/* The front, and the back the other way round */
static void box(void) {
    glBegin(GL_QUADS);
    glVertex3f(8, 8, 0.2f); glVertex3f(56, 8, 0.2f); glVertex3f(56, 56, 0.2f); glVertex3f(8, 56, 0.2f);
    glVertex3f(8, 56, 0.6f); glVertex3f(56, 56, 0.6f); glVertex3f(56, 8, 0.6f); glVertex3f(8, 8, 0.6f);
    glEnd();
}

static void walls(void) {
    quad(0, 0, 32, 64, 0.5f, 0, 0);
    quad(32, 0, 64, 64, 0.8f, 0, 0);
}

/* A box of shadow reaches from 0.2 to 0.6. The wall on the left is within it, and
 * the one on the right behind it. Counts behind the walls, as Doom 3 does. */
static void shadows(int in_one_draw) {
    if (in_one_draw && !has("GL_EXT_stencil_two_side")) { skip("shadows in one draw"); return; }
    begin(in_one_draw ? "shadows in one draw" : "shadows");
    glEnable(GL_DEPTH_TEST);
    color(0x404040);
    walls();
    glColorMask(0, 0, 0, 0);
    glDepthMask(0);
    glEnable(GL_STENCIL_TEST);
    glStencilFunc(GL_ALWAYS, 0, ~0u);
    if (in_one_draw) {
        glEnable(GL_STENCIL_TEST_TWO_SIDE_EXT);
        glActiveStencilFaceEXT(GL_BACK);
        glStencilFunc(GL_ALWAYS, 0, ~0u);
        glStencilOp(GL_KEEP, GL_INCR_WRAP_EXT, GL_KEEP);
        glActiveStencilFaceEXT(GL_FRONT);
        glStencilOp(GL_KEEP, GL_DECR_WRAP_EXT, GL_KEEP);
        box();
        glDisable(GL_STENCIL_TEST_TWO_SIDE_EXT);
    } else {
        glEnable(GL_CULL_FACE);
        glCullFace(GL_FRONT);
        glStencilOp(GL_KEEP, GL_INCR, GL_KEEP);
        box();
        glCullFace(GL_BACK);
        glStencilOp(GL_KEEP, GL_DECR, GL_KEEP);
        box();
        glDisable(GL_CULL_FACE);
    }
    glColorMask(1, 1, 1, 1);
    glStencilFunc(GL_EQUAL, 0, ~0u);
    glStencilOp(GL_KEEP, GL_KEEP, GL_KEEP);
    glDepthFunc(GL_EQUAL);
    glEnable(GL_BLEND);
    glBlendFunc(GL_ONE, GL_ONE);
    color(0x808080);
    walls();
    expect(4, 4, 0xc0c0c0, 1);
    expect(20, 32, 0x404040, 1);
    expect(44, 32, 0xc0c0c0, 1);
    end();
}

static void cube_maps(void) {
    static const unsigned colors[6] = {0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0x00ffff, 0xff00ff};
    GLuint made;
    int n;
    if (!has("GL_ARB_texture_cube_map")) { skip("cube maps"); return; }
    begin("cube maps");
    made = texture(GL_TEXTURE_CUBE_MAP_ARB);
    parameters(GL_TEXTURE_CUBE_MAP_ARB, GL_NEAREST, GL_NEAREST, GL_CLAMP_TO_EDGE);
    for (n = 0; n < 6; n++) plain(GL_TEXTURE_CUBE_MAP_POSITIVE_X_ARB + n, 0, 16, colors[n]);
    for (n = 0; n < 6; n++) {
        float to[3] = {0.2f, 0.3f, -0.1f};
        to[n / 2] = n % 2 ? -1 : 1;
        glBegin(GL_QUADS);
        glTexCoord3fv(to);
        glVertex2f(n * 10, 0); glVertex2f(n * 10 + 10, 0); glVertex2f(n * 10 + 10, 64); glVertex2f(n * 10, 64);
        glEnd();
    }
    for (n = 0; n < 6; n++) expect(n * 10 + 5, 32, colors[n], 1);
    glDisable(GL_TEXTURE_CUBE_MAP_ARB);
    glDeleteTextures(1, &made);
    end();
}

static void volumes(void) {
    unsigned char pixels[4 * 4 * 4 * 3];
    GLuint made;
    int n;
    begin("volumes");
    made = texture(GL_TEXTURE_3D);
    parameters(GL_TEXTURE_3D, GL_NEAREST, GL_NEAREST, GL_CLAMP_TO_EDGE);
    for (n = 0; n < 4 * 4 * 4 * 3; n++) pixels[n] = n / 48 * 60 + 20;
    glTexImage3D(GL_TEXTURE_3D, 0, GL_RGB8, 4, 4, 4, 0, GL_RGB, GL_UNSIGNED_BYTE, pixels);
    for (n = 0; n < 4; n++) {
        glBegin(GL_QUADS);
        glTexCoord3f(0.5f, 0.5f, (n + 0.5f) / 4);
        glVertex2f(n * 16, 0); glVertex2f(n * 16 + 16, 0); glVertex2f(n * 16 + 16, 64); glVertex2f(n * 16, 64);
        glEnd();
        expect(n * 16 + 8, 32, (n * 60 + 20) * 0x010101u, 1);
    }
    glDisable(GL_TEXTURE_3D);
    glDeleteTextures(1, &made);
    end();
}

static void borders(void) {
    static const float border[4] = {0.2f, 0.4f, 0.8f, 1};
    GLuint made;
    begin("borders");
    made = texture(GL_TEXTURE_2D);
    plain(GL_TEXTURE_2D, 0, 4, 0xff0000);
    glTexParameterfv(GL_TEXTURE_2D, GL_TEXTURE_BORDER_COLOR, border);
    parameters(GL_TEXTURE_2D, GL_NEAREST, GL_NEAREST, GL_CLAMP_TO_BORDER);
    quad(0, 0, 32, 64, 0, 2, 2);
    expect(8, 16, 0xff0000, 1);
    expect(24, 16, 0x3366cc, 1);
    /* Half of the edge, and half of the border */
    parameters(GL_TEXTURE_2D, GL_LINEAR, GL_LINEAR, GL_CLAMP);
    glBegin(GL_QUADS);
    glTexCoord2f(3, 0.5f);
    glVertex2f(32, 0); glVertex2f(64, 0); glVertex2f(64, 64); glVertex2f(32, 64);
    glEnd();
    expect(48, 32, 0x993366, 3);
    glDeleteTextures(1, &made);
    end();
}

static void logic(void) {
    static const GLenum codes[] = {
        GL_XOR, GL_INVERT, GL_AND, GL_OR, GL_COPY_INVERTED, GL_EQUIV, GL_NOR, GL_AND_REVERSE, GL_SET, GL_CLEAR,
    };
    unsigned n;
    begin("logic operations");
    for (n = 0; n < sizeof codes / sizeof *codes; n++) {
        unsigned old = 0x3c, all = 0, part;
        /* New components of 1 for red, and 0 for green and blue */
        glDisable(GL_COLOR_LOGIC_OP);
        color(old * 0x010101u);
        quad(n * 6, 0, n * 6 + 6, 64, 0, 0, 0);
        glEnable(GL_COLOR_LOGIC_OP);
        glLogicOp(codes[n]);
        color(0xff0000);
        quad(n * 6, 0, n * 6 + 6, 64, 0, 0, 0);
        for (part = 0; part < 3; part++) {
            unsigned new = part ? 0 : 0xff, is = 0;
            switch (codes[n]) {
            case GL_XOR: is = new ^ old; break;
            case GL_INVERT: is = ~old; break;
            case GL_AND: is = new & old; break;
            case GL_OR: is = new | old; break;
            case GL_COPY_INVERTED: is = ~new; break;
            case GL_EQUIV: is = ~(new ^ old); break;
            case GL_NOR: is = ~(new | old); break;
            case GL_AND_REVERSE: is = new & ~old; break;
            case GL_SET: is = 0xff; break;
            default: is = 0;
            }
            all = all << 8 | (is & 0xff);
        }
        expect(n * 6 + 3, 32, all, 0);
    }
    end();
}

static int program(GLenum target, GLuint made, const char *text) {
    GLint at;
    glBindProgramARB(target, made);
    glProgramStringARB(target, GL_PROGRAM_FORMAT_ASCII_ARB, strlen(text), text);
    glGetIntegerv(GL_PROGRAM_ERROR_POSITION_ARB, &at);
    if (at != -1) fault((const char *)glGetString(GL_PROGRAM_ERROR_STRING_ARB), at, -1);
    glEnable(target);
    return at == -1;
}

/* Light for each pixel from a normal and a direction, as in games of 2003 */
static void programs(void) {
    static const char vertex[] =
        "!!ARBvp1.0\n"
        "PARAM m[4] = { state.matrix.mvp };\n"
        "DP4 result.position.x, m[0], vertex.position;\n"
        "DP4 result.position.y, m[1], vertex.position;\n"
        "DP4 result.position.z, m[2], vertex.position;\n"
        "DP4 result.position.w, m[3], vertex.position;\n"
        "MAD result.texcoord[1], vertex.texcoord[0], {2, 2, 0, 0}, {-1, -1, 0.5, 1};\n"
        "MOV result.color, program.env[3];\n"
        "END\n";
    static const char fragment[] =
        "!!ARBfp1.0\n"
        "TEMP n, l;\n"
        "DP3 n.w, fragment.texcoord[1], fragment.texcoord[1];\n"
        "RSQ n.w, n.w;\n"
        "MUL n.xyz, fragment.texcoord[1], n.w;\n"
        "DP3_SAT l.x, n, program.local[0];\n"
        "POW l.y, l.x, program.local[1].x;\n"
        "MAD result.color.xyz, fragment.color, l.x, l.y;\n"
        "MOV result.color.w, 1;\n"
        "END\n";
    GLuint made[2];
    if (!has("GL_ARB_vertex_program") || !has("GL_ARB_fragment_program")) { skip("programs"); return; }
    begin("programs");
    glGenProgramsARB(2, made);
    if (program(GL_VERTEX_PROGRAM_ARB, made[0], vertex)
        && program(GL_FRAGMENT_PROGRAM_ARB, made[1], fragment)) {
        glProgramEnvParameter4fARB(GL_VERTEX_PROGRAM_ARB, 3, 0.5f, 0.25f, 0, 1);
        glProgramLocalParameter4fARB(GL_FRAGMENT_PROGRAM_ARB, 0, 0, 0, 1, 0);
        glProgramLocalParameter4fARB(GL_FRAGMENT_PROGRAM_ARB, 1, 8, 0, 0, 0);
        quad(0, 0, 64, 64, 0, 1, 1);
        /* The normal is (2x - 1, 2y - 1, 0.5) at (x, y) of 0 to 1. Its light is l, and
         * the color (l / 2, l / 4, 0) and l to the power of 8. */
        expect(32, 32, 0xfffffd, 4);
        expect(48, 32, 0x673a0e, 4);
        expect(48, 48, 0x4b2703, 4);
    }
    glDisable(GL_VERTEX_PROGRAM_ARB);
    glDisable(GL_FRAGMENT_PROGRAM_ARB);
    glDeleteProgramsARB(2, made);
    end();
}

/* A buffer that gets new contents before the card can have used the old ones */
static void changing_buffers(void) {
    GLuint made;
    int n;
    if (!has("GL_ARB_vertex_buffer_object")) { skip("changing buffers"); return; }
    begin("changing buffers");
    glGenBuffersARB(1, &made);
    glBindBufferARB(GL_ARRAY_BUFFER_ARB, made);
    glEnableClientState(GL_VERTEX_ARRAY);
    glEnableClientState(GL_COLOR_ARRAY);
    for (n = 0; n < 64; n++) {
        struct { float x, y; unsigned char color[4]; } *to;
        int corner;
        glBufferDataARB(GL_ARRAY_BUFFER_ARB, 4 * sizeof *to, 0, GL_STREAM_DRAW_ARB);
        to = glMapBufferARB(GL_ARRAY_BUFFER_ARB, GL_WRITE_ONLY_ARB);
        if (!to) { fault("no buffer", 0, 1); break; }
        for (corner = 0; corner < 4; corner++) {
            to[corner].x = n % 8 * 8 + (corner == 1 || corner == 2) * 8;
            to[corner].y = n / 8 * 8 + (corner >= 2) * 8;
            to[corner].color[0] = n * 4;
            to[corner].color[1] = 255 - n * 4;
            to[corner].color[2] = 7;
            to[corner].color[3] = 255;
        }
        glUnmapBufferARB(GL_ARRAY_BUFFER_ARB);
        glVertexPointer(2, GL_FLOAT, sizeof *to, 0);
        glColorPointer(4, GL_UNSIGNED_BYTE, sizeof *to, (void *)8);
        glDrawArrays(GL_QUADS, 0, 4);
    }
    for (n = 0; n < 64; n++)
        expect(n % 8 * 8 + 4, n / 8 * 8 + 4, n * 4 << 16 | (255 - n * 4) << 8 | 7, 1);
    glBindBufferARB(GL_ARRAY_BUFFER_ARB, 0);
    glDeleteBuffersARB(1, &made);
    end();
}

/* What was drawn becomes a texture, by a copy and as a target of its own. */
static void pictures_as_textures(void) {
    GLuint made, target;
    begin("copied pictures");
    color(0xff8000);
    quad(0, 0, 16, 16, 0, 0, 0);
    color(0x0080ff);
    quad(16, 0, 32, 16, 0, 0, 0);
    made = texture(GL_TEXTURE_2D);
    parameters(GL_TEXTURE_2D, GL_NEAREST, GL_NEAREST, GL_REPEAT);
    plain(GL_TEXTURE_2D, 0, 32, 0);
    glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, column_x, row_y, 32, 16);
    quad(0, 32, 64, 64, 0, 1, 0.5f);
    expect(16, 48, 0xff8000, 1);
    expect(48, 48, 0x0080ff, 1);
    glDeleteTextures(1, &made);
    end();
    if (!has("GL_EXT_framebuffer_object")) { skip("targets"); return; }
    begin("targets");
    made = texture(GL_TEXTURE_2D);
    parameters(GL_TEXTURE_2D, GL_NEAREST, GL_NEAREST, GL_REPEAT);
    plain(GL_TEXTURE_2D, 0, 64, 0);
    glDisable(GL_TEXTURE_2D);
    glGenFramebuffersEXT(1, &target);
    glBindFramebufferEXT(GL_FRAMEBUFFER_EXT, target);
    glFramebufferTexture2DEXT(GL_FRAMEBUFFER_EXT, GL_COLOR_ATTACHMENT0_EXT, GL_TEXTURE_2D, made, 0);
    if (glCheckFramebufferStatusEXT(GL_FRAMEBUFFER_EXT) != GL_FRAMEBUFFER_COMPLETE_EXT) fault("incomplete", 0, 1);
    glDisable(GL_SCISSOR_TEST);
    glViewport(0, 0, 64, 64);
    glClearColor(0, 0, 0.5f, 1);
    glClear(GL_COLOR_BUFFER_BIT);
    color(0x20c040);
    quad(16, 16, 48, 48, 0, 0, 0);
    glBindFramebufferEXT(GL_FRAMEBUFFER_EXT, 0);
    glViewport(column_x, row_y, TILE, TILE);
    glEnable(GL_SCISSOR_TEST);
    glEnable(GL_TEXTURE_2D);
    quad(0, 0, 64, 64, 0, 1, 1);
    expect(4, 4, 0x000080, 1);
    expect(32, 32, 0x20c040, 1);
    glDeleteFramebuffersEXT(1, &target);
    glDeleteTextures(1, &made);
    end();
}

static void old_ways(void) {
    static const float fog[4] = {0, 0, 1, 1};
    begin("fog");
    glEnable(GL_FOG);
    glFogi(GL_FOG_MODE, GL_LINEAR);
    glFogf(GL_FOG_START, 0);
    glFogf(GL_FOG_END, 1);
    glFogfv(GL_FOG_COLOR, fog);
    glHint(GL_FOG_HINT, GL_NICEST);
    color(0xff0000);
    quad(0, 0, 32, 64, 0.25f, 0, 0);
    quad(32, 0, 64, 64, 0.75f, 0, 0);
    expect(16, 32, 0xbf0040, 3);
    expect(48, 32, 0x4000bf, 3);
    /* e to the power of -d, and of -d * d */
    glFogf(GL_FOG_DENSITY, 2);
    glFogi(GL_FOG_MODE, GL_EXP);
    quad(0, 0, 32, 32, 0.25f, 0, 0);
    expect(16, 16, 0x9b0064, 4);
    glFogi(GL_FOG_MODE, GL_EXP2);
    quad(32, 0, 64, 32, 0.25f, 0, 0);
    expect(48, 16, 0xc70038, 4);
    /* As far away as in a game, and from a program for each pixel. For those, the
       driver takes -z as the distance, so things have to be in front of the eye. */
    glFogi(GL_FOG_MODE, GL_LINEAR);
    glFogf(GL_FOG_START, 100);
    glFogf(GL_FOG_END, 900);
    glScalef(1, 1, -1000);
    glMatrixMode(GL_PROJECTION);
    glScalef(1, 1, -0.001f);
    glMatrixMode(GL_MODELVIEW);
    quad(0, 0, 32, 32, 0.5f, 0, 0);
    expect(16, 16, 0x800080, 4);
    if (has("GL_ARB_fragment_program")) {
        GLuint made;
        glGenProgramsARB(1, &made);
        if (program(GL_FRAGMENT_PROGRAM_ARB, made,
                "!!ARBfp1.0\nOPTION ARB_fog_linear;\nMOV result.color, fragment.color;\nEND\n")) {
            quad(32, 0, 64, 32, 0.7f, 0, 0);
            expect(48, 16, 0x4000bf, 4);
        }
        glDisable(GL_FRAGMENT_PROGRAM_ARB);
        glDeleteProgramsARB(1, &made);
    }
    end();

    begin("alpha test and blending");
    glEnable(GL_ALPHA_TEST);
    glAlphaFunc(GL_GREATER, 0.5f);
    glColor4f(1, 0, 0, 0.4f);
    quad(0, 0, 32, 32, 0, 0, 0);
    glColor4f(0, 1, 0, 0.6f);
    quad(32, 0, 64, 32, 0, 0, 0);
    glDisable(GL_ALPHA_TEST);
    glEnable(GL_BLEND);
    color(0x808080);
    quad(0, 32, 64, 64, 0, 0, 0);
    glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
    glColor4f(1, 0, 0, 0.5f);
    quad(0, 32, 32, 64, 0, 0, 0);
    glBlendFunc(GL_DST_COLOR, GL_ZERO);
    glColor4f(1, 0.5f, 0, 1);
    quad(32, 32, 64, 64, 0, 0, 0);
    expect(16, 16, 0x000000, 0);
    expect(48, 16, 0x00ff00, 0);
    expect(16, 48, 0xc04040, 2);
    expect(48, 48, 0x804000, 2);
    end();

    begin("lines and points");
    color(0xffffff);
    glBegin(GL_LINES);
    glVertex2f(4, 10.5f); glVertex2f(40, 10.5f);
    glVertex2f(50.5f, 4); glVertex2f(50.5f, 40);
    glEnd();
    glPointSize(8);
    glBegin(GL_POINTS);
    glVertex2f(16, 40);
    glEnd();
    glPolygonMode(GL_FRONT_AND_BACK, GL_LINE);
    quad(30.5f, 44.5f, 44.5f, 58.5f, 0, 0, 0);
    expect(20, 10, 0xffffff, 0);
    expect(20, 11, 0, 0);
    expect(50, 20, 0xffffff, 0);
    expect(51, 20, 0, 0);
    expect(13, 37, 0xffffff, 0);
    expect(18, 42, 0xffffff, 0);
    expect(22, 40, 0, 0);
    expect(37, 51, 0, 0);
    expect(30, 51, 0xffffff, 0);
    end();

    begin("depth");
    {
        float depth[2] = {0, 0};
        glEnable(GL_DEPTH_TEST);
        color(0xff0000);
        quad(0, 0, 64, 64, 0.5f, 0, 0);
        glDepthFunc(GL_LESS);
        color(0x00ff00);
        quad(0, 0, 32, 32, 0.5f, 0, 0);
        glEnable(GL_POLYGON_OFFSET_FILL);
        glPolygonOffset(-1, -4);
        quad(32, 0, 64, 32, 0.5f, 0, 0);
        glDisable(GL_POLYGON_OFFSET_FILL);
        glDepthRange(0, 0.5f);
        color(0x0000ff);
        quad(0, 32, 32, 64, 0.8f, 0, 0);
        expect(16, 16, 0xff0000, 0);
        expect(48, 16, 0x00ff00, 0);
        expect(16, 48, 0x0000ff, 0);
        glReadPixels(column_x + 16, row_y + 48, 1, 1, GL_DEPTH_COMPONENT, GL_FLOAT, &depth[0]);
        glReadPixels(column_x + 48, row_y + 48, 1, 1, GL_DEPTH_COMPONENT, GL_FLOAT, &depth[1]);
        if (depth[0] < 0.399f || depth[0] > 0.401f) fault("depth in thousandths", depth[0] * 1000, 400);
        if (depth[1] < 0.499f || depth[1] > 0.501f) fault("depth in thousandths", depth[1] * 1000, 500);
    }
    end();
}

static void display(void) {
    static int is_done;
    if (is_done) return;
    is_done = 1;
    printf("%s, %s\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));
    several_textures();
    levels();
    compressed_textures();
    visible_pixels();
    shadows(0);
    shadows(1);
    cube_maps();
    volumes();
    borders();
    logic();
    programs();
    changing_buffers();
    pictures_as_textures();
    old_ways();
    glutSwapBuffers();
    glFinish();
    printf("%d of %d are wrong.\n", failures, number);
    fflush(stdout);
    if (!stays) exit(failures != 0);
}

int main(int count, char **arguments) {
    stays = count > 1 && !strcmp(arguments[1], "stay");
    glutInit(&count, arguments);
    glutInitDisplayMode(GLUT_RGBA | GLUT_DOUBLE | GLUT_DEPTH | GLUT_STENCIL);
    glutInitWindowSize(COLUMNS * TILE, ROWS * TILE);
    glutInitWindowPosition(20, 60);
    glutCreateWindow("OpenGL");
    glutDisplayFunc(display);
    glutMainLoop();
    return 0;
}
