/*
 * Draws what programs of 1999 to 2004 set in OpenGL without programs for the card, once
 * with the card and twice with Apple's own renderers, which need none, and compares them.
 * For Mac OS X as a guest, to test the model of the Radeon 9000 with ATI's driver:
 *
 *     gcc -std=c99 -O1 fixed.c -o fixed -framework GLUT -framework OpenGL
 *     ./fixed [stay | NUMBER [LAST]]
 *
 * Each scene has a tile in the window, from the lower left. The window shows those of the
 * card, those of the other renderer, and where they differ. It prints a line per scene:
 * how many of the 4096 pixels differ by more than 24 of 255, by more than 6, and the
 * largest difference. Edges may differ by a pixel, so a few are no fault. With numbers,
 * only these scenes are drawn.
 */
#include <GLUT/glut.h>
#include <OpenGL/OpenGL.h>
#include <OpenGL/gl.h>
#include <OpenGL/glext.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { TILE = 64, COLUMNS = 8, ROWS = 8, WIDTH = TILE * COLUMNS, HEIGHT = TILE * ROWS };

static int has(const char *extension) {
    const char *all = (const char *)glGetString(GL_EXTENSIONS);
    size_t length = strlen(extension);
    while (all && (all = strstr(all, extension))) {
        if (all[length] == ' ' || !all[length]) return 1;
        all += length;
    }
    return 0;
}

static void flat_view(void) {
    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    glOrtho(0, TILE, 0, TILE, 0, -1);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();
}

static void deep_view(void) {
    glMatrixMode(GL_PROJECTION);
    glLoadIdentity();
    glFrustum(-0.5, 0.5, -0.5, 0.5, 1, 20);
    glMatrixMode(GL_MODELVIEW);
    glLoadIdentity();
    glTranslatef(0, 0, -3);
    glRotatef(30, 1, 0.5f, 0);
    glEnable(GL_DEPTH_TEST);
}

static void quad(float x0, float y0, float x1, float y1, float z, float s, float t) {
    glBegin(GL_QUADS);
    glNormal3f(0, 0, 1);
    glTexCoord2f(0, 0); glVertex3f(x0, y0, z);
    glTexCoord2f(s, 0); glVertex3f(x1, y0, z);
    glTexCoord2f(s, t); glVertex3f(x1, y1, z);
    glTexCoord2f(0, t); glVertex3f(x0, y1, z);
    glEnd();
}

static void ball_corner(int i, int k) {
    float a = i * 2 * (float)M_PI / 24, b = (k / 16.0f - 0.5f) * (float)M_PI;
    float x = cosf(a) * cosf(b), y = sinf(b), z = sinf(a) * cosf(b);
    glColor4f(0.5f + x / 2, 0.5f + y / 2, 0.5f + z / 2, 1);
    glTexCoord2f(i / 6.0f, k / 4.0f);
    glNormal3f(x, y, z);
    glVertex3f(x, y, z);
}

static void ball(void) {
    int i, k;
    for (k = 0; k < 16; k++) {
        glBegin(GL_TRIANGLE_STRIP);
        for (i = 0; i <= 24; i++) {
            ball_corner(i, k + 1);
            ball_corner(i, k);
        }
        glEnd();
    }
}

static GLuint texture(GLenum target, GLint filter, GLint wrap) {
    GLuint made;
    glGenTextures(1, &made);
    glBindTexture(target, made);
    glTexParameteri(target, GL_TEXTURE_MIN_FILTER, filter);
    glTexParameteri(target, GL_TEXTURE_MAG_FILTER, filter);
    glTexParameteri(target, GL_TEXTURE_WRAP_S, wrap);
    glTexParameteri(target, GL_TEXTURE_WRAP_T, wrap);
    glEnable(target);
    return made;
}

/* A picture whose places all differ, with alpha from 0 to 1 */
static void picture(GLenum target, int size, GLint format) {
    static unsigned char pixels[64 * 64 * 4];
    int x, y;
    for (y = 0; y < size; y++) for (x = 0; x < size; x++) {
        unsigned char *p = pixels + (y * size + x) * 4;
        int check = (x * 8 / size ^ y * 8 / size) & 1;
        p[0] = x * 255 / size;
        p[1] = y * 255 / size;
        p[2] = check ? 255 : 40;
        p[3] = (x + y) * 255 / (2 * size);
    }
    glTexImage2D(target, 0, format, size, size, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
}

static void plain(int size, unsigned rgba) {
    static unsigned char pixels[64 * 64 * 4];
    int n;
    for (n = 0; n < size * size * 4; n++) pixels[n] = rgba >> (24 - n % 4 * 8);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, size, size, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
}

static void light(int n, float x, float y, float z, float w, float r, float g, float b) {
    float place[4] = {x, y, z, w}, color[4] = {r, g, b, 1}, shine[4] = {1, 1, 1, 1};
    glPushMatrix();
    glLoadIdentity();
    glLightfv(GL_LIGHT0 + n, GL_POSITION, place);
    glPopMatrix();
    glLightfv(GL_LIGHT0 + n, GL_DIFFUSE, color);
    glLightfv(GL_LIGHT0 + n, GL_SPECULAR, shine);
    glEnable(GL_LIGHT0 + n);
    glEnable(GL_LIGHTING);
}

static void material(float shininess) {
    static const float color[4] = {0.8f, 0.6f, 0.3f, 1}, shine[4] = {0.8f, 0.8f, 0.8f, 1}, own[4] = {0.1f, 0, 0.1f, 1};
    glMaterialfv(GL_FRONT_AND_BACK, GL_AMBIENT_AND_DIFFUSE, color);
    glMaterialfv(GL_FRONT_AND_BACK, GL_SPECULAR, shine);
    glMaterialfv(GL_FRONT_AND_BACK, GL_EMISSION, own);
    glMaterialf(GL_FRONT_AND_BACK, GL_SHININESS, shininess);
}

/* ---- The scenes: each returns 0 if a renderer does not offer it. */

static int far_light(void) { deep_view(); material(20); light(0, 1, 1, 1, 0, 1, 1, 1); ball(); return 1; }
static int near_light(void) {
    deep_view(); material(20); light(0, 1.5f, 1, 0, 1, 1, 1, 1);
    glLightf(GL_LIGHT0, GL_LINEAR_ATTENUATION, 0.3f); glLightf(GL_LIGHT0, GL_QUADRATIC_ATTENUATION, 0.1f);
    ball(); return 1;
}
static int cone(void) {
    static const float to[3] = {-0.2f, -0.2f, -1};
    deep_view(); material(5); light(0, 0.5f, 0.5f, 0.5f, 1, 1, 1, 0.5f);
    glPushMatrix(); glLoadIdentity(); glLightfv(GL_LIGHT0, GL_SPOT_DIRECTION, to); glPopMatrix();
    glLightf(GL_LIGHT0, GL_SPOT_CUTOFF, 15); glLightf(GL_LIGHT0, GL_SPOT_EXPONENT, 8);
    ball(); return 1;
}
static int near_viewer(void) {
    deep_view(); material(30); light(0, 1, 1, 1, 0, 0.4f, 0.4f, 0.4f); light(1, -1.5f, 0, -1, 1, 0, 0, 1);
    glLightModeli(GL_LIGHT_MODEL_LOCAL_VIEWER, 1); ball(); return 1;
}
static int both_sides(void) {
    static const float back[4] = {0.1f, 0.2f, 1, 1};
    static const GLdouble plane[4] = {0, 0, -1, 0.3};
    deep_view(); material(20); light(0, 0, 0, 1, 0, 1, 1, 1);
    glLightModeli(GL_LIGHT_MODEL_TWO_SIDE, 1);
    glMaterialfv(GL_BACK, GL_AMBIENT_AND_DIFFUSE, back);
    glClipPlane(GL_CLIP_PLANE0, plane); glEnable(GL_CLIP_PLANE0);
    ball(); return 1;
}
static int many_lights(void) {
    int n;
    deep_view(); material(10);
    for (n = 0; n < 8; n++) light(n, cosf(n) * 2, sinf(n) * 2, n - 4, n % 2, n % 3 == 0, n % 3 == 1, n % 3 == 2);
    ball(); return 1;
}
static int material_from_color(void) {
    deep_view(); material(20); light(0, 1, 1, 1, 0, 1, 1, 1);
    glColorMaterial(GL_FRONT_AND_BACK, GL_AMBIENT_AND_DIFFUSE); glEnable(GL_COLOR_MATERIAL); ball(); return 1;
}
static int shine_after_texture(void) {
    deep_view(); material(20); light(0, 1, 1, 1, 0, 1, 1, 1);
    texture(GL_TEXTURE_2D, GL_LINEAR, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    glLightModeli(GL_LIGHT_MODEL_COLOR_CONTROL, GL_SEPARATE_SPECULAR_COLOR); ball(); return 1;
}
static int second_color(void) {
    if (!has("GL_EXT_secondary_color")) return 0;
    flat_view(); glEnable(GL_COLOR_SUM_EXT);
    texture(GL_TEXTURE_2D, GL_NEAREST, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    glColor3f(0.5f, 0.5f, 0.5f);
    glBegin(GL_TRIANGLE_FAN);
    glSecondaryColor3fEXT(0.5f, 0, 0); glTexCoord2f(0, 0); glVertex2f(0, 0);
    glSecondaryColor3fEXT(0, 0.5f, 0); glTexCoord2f(1, 0); glVertex2f(64, 0);
    glSecondaryColor3fEXT(0, 0, 0.5f); glTexCoord2f(1, 1); glVertex2f(64, 64);
    glSecondaryColor3fEXT(0, 0, 0); glTexCoord2f(0, 1); glVertex2f(0, 64);
    glEnd(); return 1;
}
static int normals_scaled(int how) {
    deep_view(); material(20); light(0, 1, 1, 1, 0, 1, 1, 1);
    glScalef(0.5f, 0.5f, 0.5f); glEnable(how ? GL_RESCALE_NORMAL : GL_NORMALIZE); ball(); return 1;
}
static int normals_one(void) { return normals_scaled(0); }
static int normals_rescaled(void) { return normals_scaled(1); }
static int flat_lit(void) { deep_view(); material(20); light(0, 1, 1, 1, 0, 1, 1, 1); glShadeModel(GL_FLAT); ball(); return 1; }

static int made_coordinates(GLint how) {
    static const float s[4] = {0.7f, 0.2f, 0, 0.5f}, t[4] = {0, 0.6f, 0.3f, 0.5f};
    deep_view(); texture(GL_TEXTURE_2D, GL_LINEAR, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE);
    glTexGeni(GL_S, GL_TEXTURE_GEN_MODE, how); glTexGeni(GL_T, GL_TEXTURE_GEN_MODE, how);
    glTexGenfv(GL_S, GL_OBJECT_PLANE, s); glTexGenfv(GL_T, GL_OBJECT_PLANE, t);
    glTexGenfv(GL_S, GL_EYE_PLANE, s); glTexGenfv(GL_T, GL_EYE_PLANE, t);
    glEnable(GL_TEXTURE_GEN_S); glEnable(GL_TEXTURE_GEN_T); ball(); return 1;
}
static int from_model(void) { return made_coordinates(GL_OBJECT_LINEAR); }
static int from_eye(void) { return made_coordinates(GL_EYE_LINEAR); }
static int from_sphere(void) { return made_coordinates(GL_SPHERE_MAP); }
static int cube(GLint how) {
    int n;
    static const GLenum parts[3] = {GL_S, GL_T, GL_R}, ons[3] = {GL_TEXTURE_GEN_S, GL_TEXTURE_GEN_T, GL_TEXTURE_GEN_R};
    if (!has("GL_ARB_texture_cube_map")) return 0;
    deep_view(); texture(GL_TEXTURE_CUBE_MAP_ARB, GL_NEAREST, GL_CLAMP_TO_EDGE);
    for (n = 0; n < 6; n++) picture(GL_TEXTURE_CUBE_MAP_POSITIVE_X_ARB + n, 8, GL_RGB8);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE);
    for (n = 0; n < 3; n++) { glTexGeni(parts[n], GL_TEXTURE_GEN_MODE, how); glEnable(ons[n]); }
    ball(); return 1;
}
static int cube_reflection(void) { return cube(GL_REFLECTION_MAP_ARB); }
static int cube_normal(void) { return cube(GL_NORMAL_MAP_ARB); }
static int moved_coordinates(void) {
    flat_view(); texture(GL_TEXTURE_2D, GL_NEAREST, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    glMatrixMode(GL_TEXTURE); glLoadIdentity(); glTranslatef(0.3f, 0.1f, 0); glRotatef(30, 0, 0, 1); glScalef(2, 1, 1);
    glMatrixMode(GL_MODELVIEW); glColor3f(1, 1, 1); quad(0, 0, 64, 64, 0, 1, 1); return 1;
}
static int projected(void) {
    static const float s[4] = {1, 0, 0, 0}, t[4] = {0, 1, 0, 0}, q[4] = {0, 0, 0.3f, 1};
    deep_view(); texture(GL_TEXTURE_2D, GL_LINEAR, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    glTexGeni(GL_S, GL_TEXTURE_GEN_MODE, GL_OBJECT_LINEAR); glTexGeni(GL_T, GL_TEXTURE_GEN_MODE, GL_OBJECT_LINEAR); glTexGeni(GL_Q, GL_TEXTURE_GEN_MODE, GL_OBJECT_LINEAR);
    glTexGenfv(GL_S, GL_OBJECT_PLANE, s); glTexGenfv(GL_T, GL_OBJECT_PLANE, t); glTexGenfv(GL_Q, GL_OBJECT_PLANE, q);
    glEnable(GL_TEXTURE_GEN_S); glEnable(GL_TEXTURE_GEN_T); glEnable(GL_TEXTURE_GEN_Q);
    ball(); return 1;
}

static int fog(GLint mode) {
    static const float color[4] = {0.2f, 0.4f, 1, 1};
    deep_view(); glEnable(GL_FOG); glFogi(GL_FOG_MODE, mode); glFogfv(GL_FOG_COLOR, color);
    glFogf(GL_FOG_DENSITY, 0.35f); glFogf(GL_FOG_START, 2); glFogf(GL_FOG_END, 3.5f);
    ball(); return 1;
}
static int fog_line(void) { return fog(GL_LINEAR); }
static int fog_exp(void) { return fog(GL_EXP); }
static int fog_exp2(void) { return fog(GL_EXP2); }
static int fog_from_vertices(void) {
    static const float color[4] = {1, 1, 0, 1};
    if (!has("GL_EXT_fog_coord")) return 0;
    flat_view(); glEnable(GL_FOG); glFogi(GL_FOG_MODE, GL_LINEAR); glFogfv(GL_FOG_COLOR, color); glFogf(GL_FOG_START, 0); glFogf(GL_FOG_END, 1);
    glFogi(GL_FOG_COORDINATE_SOURCE_EXT, GL_FOG_COORDINATE_EXT);
    glColor3f(0, 0, 1);
    glBegin(GL_TRIANGLE_FAN);
    glFogCoordfEXT(0); glVertex2f(0, 0); glFogCoordfEXT(1); glVertex2f(64, 0); glFogCoordfEXT(0.8f); glVertex2f(64, 64); glFogCoordfEXT(0.2f); glVertex2f(0, 64);
    glEnd(); return 1;
}

static int combined(const GLint (*how)[2], int count, int needs_dot) {
    static const float constant[4] = {0.2f, 0.7f, 0.5f, 0.4f};
    int n;
    if (!has("GL_ARB_texture_env_combine") && !has("GL_EXT_texture_env_combine")) return 0;
    if (needs_dot && !has("GL_ARB_texture_env_dot3")) return 0;
    flat_view(); texture(GL_TEXTURE_2D, GL_NEAREST, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_COMBINE_ARB); glTexEnvfv(GL_TEXTURE_ENV, GL_TEXTURE_ENV_COLOR, constant);
    for (n = 0; n < count; n++) glTexEnvi(GL_TEXTURE_ENV, how[n][0], how[n][1]);
    glBegin(GL_TRIANGLE_FAN);
    glColor4f(1, 0, 0.3f, 1); glTexCoord2f(0, 0); glVertex2f(0, 0); glColor4f(0, 1, 0.6f, 0.7f); glTexCoord2f(1, 0); glVertex2f(64, 0);
    glColor4f(1, 1, 0, 0.3f); glTexCoord2f(1, 1); glVertex2f(64, 64); glColor4f(0.2f, 0.2f, 1, 0); glTexCoord2f(0, 1); glVertex2f(0, 64);
    glEnd(); return 1;
}
#define COMBINED(name, needs, ...) static int name(void) { static const GLint how[][2] = {__VA_ARGS__}; return combined(how, sizeof how / sizeof *how, needs); }
COMBINED(add, 0, {GL_COMBINE_RGB_ARB, GL_ADD})
COMBINED(add_signed, 0, {GL_COMBINE_RGB_ARB, GL_ADD_SIGNED_ARB})
COMBINED(mixed, 0, {GL_COMBINE_RGB_ARB, GL_INTERPOLATE_ARB}, {GL_SOURCE2_RGB_ARB, GL_TEXTURE}, {GL_OPERAND2_RGB_ARB, GL_SRC_ALPHA})
COMBINED(subtracted, 0, {GL_COMBINE_RGB_ARB, GL_SUBTRACT_ARB})
COMBINED(turned_scaled, 0, {GL_COMBINE_RGB_ARB, GL_MODULATE}, {GL_OPERAND0_RGB_ARB, GL_ONE_MINUS_SRC_COLOR}, {GL_SOURCE1_RGB_ARB, GL_CONSTANT_ARB}, {GL_RGB_SCALE_ARB, 2})
COMBINED(alpha_as_color, 0, {GL_COMBINE_RGB_ARB, GL_MODULATE}, {GL_OPERAND0_RGB_ARB, GL_SRC_ALPHA}, {GL_OPERAND1_RGB_ARB, GL_ONE_MINUS_SRC_ALPHA})
COMBINED(dot3, 1, {GL_COMBINE_RGB_ARB, GL_DOT3_RGB_ARB})
COMBINED(dot3_alpha, 1, {GL_COMBINE_RGB_ARB, GL_DOT3_RGBA_ARB})
static int environment(GLint mode, GLint format) {
    static const float constant[4] = {0.2f, 0.7f, 0.5f, 0.4f};
    flat_view(); texture(GL_TEXTURE_2D, GL_NEAREST, GL_REPEAT); picture(GL_TEXTURE_2D, 32, format);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, mode); glTexEnvfv(GL_TEXTURE_ENV, GL_TEXTURE_ENV_COLOR, constant);
    glClearColor(0.3f, 0.3f, 0.3f, 1); glClear(GL_COLOR_BUFFER_BIT); glEnable(GL_BLEND); glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
    glColor4f(1, 0.6f, 0.4f, 0.9f); quad(0, 0, 64, 64, 0, 1, 1); return 1;
}
static int decal(void) { return environment(GL_DECAL, GL_RGBA8); }
static int blended(void) { return environment(GL_BLEND, GL_RGBA8); }
static int only_light(void) { return environment(GL_MODULATE, GL_LUMINANCE8); }
static int only_alpha(void) { return environment(GL_MODULATE, GL_ALPHA8); }
static int light_and_alpha(void) { return environment(GL_MODULATE, GL_LUMINANCE8_ALPHA8); }
static int intensity(void) { return environment(GL_REPLACE, GL_INTENSITY8); }
static int bits_16(void) { return environment(GL_REPLACE, GL_RGB5); }
static int bits_4444(void) { return environment(GL_REPLACE, GL_RGBA4); }
static int bits_5551(void) { return environment(GL_REPLACE, GL_RGB5_A1); }
static int dxt(GLenum format, int size) {
    static const unsigned char data[2][16] = {{0x00, 0xf8, 0x1f, 0x00, 0xe4, 0x55, 0xaa, 0xff, 0x1f, 0x00, 0x00, 0xf8, 0xe4, 0x55, 0xaa, 0xff}, {0xff, 0x84, 0x21, 0x99, 0x40, 0x77, 0x10, 0x32, 0x00, 0xf8, 0x1f, 0x00, 0xe4, 0x55, 0xaa, 0xff}};
    unsigned char blocks[256]; int n;
    if (!has("GL_EXT_texture_compression_s3tc")) return 0;
    flat_view(); texture(GL_TEXTURE_2D, GL_NEAREST, GL_REPEAT);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE);
    /* Sixteen blocks, which are all the same */
    for (n = 0; n < 16; n++) memcpy(blocks + n * size, size == 8 ? data[0] + 8 * (format == GL_COMPRESSED_RGBA_S3TC_DXT1_EXT) : data[1], size);
    glCompressedTexImage2DARB(GL_TEXTURE_2D, 0, format, 16, 16, 0, size * 16, blocks);
    glClearColor(0, 0.5f, 0, 1); glClear(GL_COLOR_BUFFER_BIT); glEnable(GL_BLEND); glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
    quad(0, 0, 64, 64, 0, 1, 1); return 1;
}
static int dxt1(void) { return dxt(GL_COMPRESSED_RGB_S3TC_DXT1_EXT, 8); }
static int dxt1_alpha(void) { return dxt(GL_COMPRESSED_RGBA_S3TC_DXT1_EXT, 8); }
static int dxt3(void) { return dxt(GL_COMPRESSED_RGBA_S3TC_DXT3_EXT, 16); }
static int dxt5(void) { return dxt(GL_COMPRESSED_RGBA_S3TC_DXT5_EXT, 16); }
static int volume(void) {
    unsigned char pixels[8 * 8 * 8 * 4]; int n;
    flat_view(); texture(GL_TEXTURE_3D, GL_LINEAR, GL_REPEAT);
    for (n = 0; n < 8 * 8 * 8; n++) { pixels[n * 4] = n % 8 * 36; pixels[n * 4 + 1] = n / 8 % 8 * 36; pixels[n * 4 + 2] = n / 64 * 36; pixels[n * 4 + 3] = 255; }
    glTexImage3D(GL_TEXTURE_3D, 0, GL_RGBA8, 8, 8, 8, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE);
    glBegin(GL_TRIANGLE_FAN);
    glTexCoord3f(0.1f, 0.1f, 0); glVertex2f(0, 0); glTexCoord3f(0.9f, 0.1f, 0.3f); glVertex2f(64, 0); glTexCoord3f(0.9f, 0.9f, 0.9f); glVertex2f(64, 64); glTexCoord3f(0.1f, 0.9f, 0.6f); glVertex2f(0, 64);
    glEnd(); return 1;
}
static int any_size(void) {
    unsigned char pixels[10 * 6 * 4]; int n;
    if (!has("GL_EXT_texture_rectangle")) return 0;
    flat_view(); texture(GL_TEXTURE_RECTANGLE_EXT, GL_NEAREST, GL_CLAMP_TO_EDGE);
    for (n = 0; n < 60 * 4; n++) pixels[n] = n * 53;
    glTexImage2D(GL_TEXTURE_RECTANGLE_EXT, 0, GL_RGBA8, 10, 6, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE); quad(0, 0, 64, 64, 0, 10, 6); return 1;
}
static int mirrored(void) {
    if (!has("GL_ARB_texture_mirrored_repeat") && !has("GL_IBM_texture_mirrored_repeat")) return 0;
    flat_view(); texture(GL_TEXTURE_2D, GL_NEAREST, 0x8370); picture(GL_TEXTURE_2D, 16, GL_RGB8);
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE); quad(0, 0, 64, 64, 0, 3, 3); return 1;
}
static int three_units(void) {
    int n;
    static const GLint modes[3] = {GL_REPLACE, GL_ADD, GL_MODULATE};
    static const unsigned colors[3] = {0x40302010, 0x10504030, 0xff80c0ff};
    flat_view();
    for (n = 0; n < 3; n++) {
        glActiveTextureARB(GL_TEXTURE0_ARB + n); texture(GL_TEXTURE_2D, GL_NEAREST, GL_REPEAT);
        if (n == 1) picture(GL_TEXTURE_2D, 16, GL_RGBA8); else plain(8, colors[n]);
        glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, modes[n]);
        glTexGeni(GL_S, GL_TEXTURE_GEN_MODE, GL_OBJECT_LINEAR); glTexGeni(GL_T, GL_TEXTURE_GEN_MODE, GL_OBJECT_LINEAR);
        { float s[4] = {1 / 64.0f, 0, 0, 0}, t[4] = {0, 1 / 64.0f, 0, 0}; glTexGenfv(GL_S, GL_OBJECT_PLANE, s); glTexGenfv(GL_T, GL_OBJECT_PLANE, t); }
        glEnable(GL_TEXTURE_GEN_S); glEnable(GL_TEXTURE_GEN_T);
    }
    quad(0, 0, 64, 64, 0, 1, 1); return 1;
}

static int points(void) {
    int n; flat_view();
    for (n = 0; n < 9; n++) { glPointSize(n * 2 + 1); glColor3f(1, n / 9.0f, 0); glBegin(GL_POINTS); glVertex2f(n % 3 * 21 + 10.5f, n / 3 * 21 + 10.5f); glEnd(); }
    return 1;
}
static int far_points(void) {
    static const float weaker[3] = {0, 0, 0.02f}; int n;
    if (!has("GL_ARB_point_parameters")) return 0;
    deep_view(); glPointSize(4); glPointParameterfvARB(GL_POINT_DISTANCE_ATTENUATION_ARB, weaker);
    glBegin(GL_POINTS); for (n = 0; n < 12; n++) { glColor3f(1, 1, n / 12.0f); glVertex3f(cosf(n), sinf(n), n / 6.0f - 1); } glEnd(); return 1;
}
static int wide_lines(void) {
    int n; flat_view();
    for (n = 0; n < 6; n++) { glLineWidth(n * 1.5f + 1); glColor3f(0, 1, n / 6.0f); glBegin(GL_LINES); glVertex2f(3, n * 10 + 5); glVertex2f(50, n * 10 + 9); glEnd(); }
    glLineWidth(5); glBegin(GL_LINES); glVertex2f(58, 3); glVertex2f(58, 60); glEnd(); return 1;
}
static int dashed(void) {
    flat_view(); glEnable(GL_LINE_STIPPLE); glLineStipple(2, 0x0f35); glColor3f(1, 1, 1);
    glBegin(GL_LINES); glVertex2f(2, 10.5f); glVertex2f(62, 10.5f); glVertex2f(20.5f, 2); glVertex2f(20.5f, 62); glEnd(); return 1;
}
static int pattern(void) {
    GLubyte bits[128]; int n; for (n = 0; n < 128; n++) bits[n] = n / 4 % 8 < 4 ? 0xf0 : 0x33;
    flat_view(); glEnable(GL_POLYGON_STIPPLE); glPolygonStipple(bits); glColor3f(1, 1, 0); quad(4, 4, 60, 60, 0, 0, 0); return 1;
}
static int as_lines(void) { deep_view(); glPolygonMode(GL_FRONT_AND_BACK, GL_LINE); ball(); return 1; }
static int as_points(void) { deep_view(); glPolygonMode(GL_FRONT_AND_BACK, GL_POINT); glPointSize(2); ball(); return 1; }
static int smooth_lines(void) {
    int n; flat_view(); glEnable(GL_LINE_SMOOTH); glEnable(GL_BLEND); glBlendFunc(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA); glColor3f(1, 1, 1);
    for (n = 0; n < 6; n++) { glBegin(GL_LINES); glVertex2f(3, 3 + n); glVertex2f(60, n * 11 + 3); glEnd(); } return 1;
}

static int blending(GLenum equation, GLenum from, GLenum to) {
    if (equation && !has("GL_EXT_blend_subtract") && !has("GL_ARB_imaging")) return 0;
    flat_view(); glBegin(GL_TRIANGLE_FAN); glColor3f(1, 0, 0); glVertex2f(0, 0); glColor3f(0, 1, 0); glVertex2f(64, 0); glColor3f(0, 0, 1); glVertex2f(64, 64); glColor3f(1, 1, 1); glVertex2f(0, 64); glEnd();
    glEnable(GL_BLEND); if (equation) glBlendEquationEXT(equation); glBlendFunc(from, to);
    glBegin(GL_TRIANGLE_FAN); glColor4f(0.3f, 0.9f, 0.5f, 0.2f); glVertex2f(8, 8); glColor4f(0.9f, 0.3f, 0.5f, 0.5f); glVertex2f(56, 8); glColor4f(0.5f, 0.5f, 0.1f, 0.8f); glVertex2f(56, 56); glColor4f(0.6f, 0.2f, 0.9f, 1); glVertex2f(8, 56); glEnd(); return 1;
}
static int blend_minus(void) { return blending(GL_FUNC_REVERSE_SUBTRACT_EXT, GL_SRC_ALPHA, GL_ONE); }
static int blend_colors(void) { return blending(0, GL_ONE_MINUS_DST_COLOR, GL_ONE_MINUS_SRC_COLOR); }
static int clipped(void) {
    static const GLdouble a[4] = {1, 0.4, 0, 0.3}, b[4] = {0, -1, 0.3, 0.5};
    deep_view(); glClipPlane(GL_CLIP_PLANE0, a); glClipPlane(GL_CLIP_PLANE3, b); glEnable(GL_CLIP_PLANE0); glEnable(GL_CLIP_PLANE3); ball(); return 1;
}
static int numbered(void) {
    static float corners[25 * 6]; static GLushort numbers[96]; int x, y, n = 0;
    for (y = 0; y < 5; y++) for (x = 0; x < 5; x++) { float *c = corners + (y * 5 + x) * 6; c[0] = x / 4.0f; c[1] = y / 4.0f; c[2] = (x + y) % 2; c[3] = x * 15 + 2; c[4] = y * 15 + 2; c[5] = 0; }
    for (y = 0; y < 4; y++) for (x = 0; x < 4; x++) { int c = y * 5 + x; numbers[n++] = c; numbers[n++] = c + 1; numbers[n++] = c + 6; numbers[n++] = c; numbers[n++] = c + 6; numbers[n++] = c + 5; }
    flat_view(); glEnableClientState(GL_VERTEX_ARRAY); glEnableClientState(GL_COLOR_ARRAY);
    glColorPointer(3, GL_FLOAT, 24, corners); glVertexPointer(3, GL_FLOAT, 24, corners + 3);
    glDrawElements(GL_TRIANGLES, 96, GL_UNSIGNED_SHORT, numbers); return 1;
}
static int run_program(const char *text) {
    GLuint made; GLint at;
    if (!has("GL_ARB_vertex_program")) return 0;
    glGenProgramsARB(1, &made); glBindProgramARB(GL_VERTEX_PROGRAM_ARB, made);
    glProgramStringARB(GL_VERTEX_PROGRAM_ARB, GL_PROGRAM_FORMAT_ASCII_ARB, strlen(text), text);
    glGetIntegerv(GL_PROGRAM_ERROR_POSITION_ARB, &at); if (at != -1) printf("    vertex program: %s\n", glGetString(GL_PROGRAM_ERROR_STRING_ARB));
    glEnable(GL_VERTEX_PROGRAM_ARB); return 1;
}
#define PLACE "DP4 result.position.x, m[0], p;\nDP4 result.position.y, m[1], p;\nDP4 result.position.z, m[2], p;\nDP4 result.position.w, m[3], p;\n"
static int vertex_program(void) {
    deep_view(); texture(GL_TEXTURE_2D, GL_LINEAR, GL_REPEAT); picture(GL_TEXTURE_2D, 32, GL_RGBA8);
    if (!run_program("!!ARBvp1.0\nPARAM m[4] = { state.matrix.mvp };\nPARAM k = {0.5, 3.0, 0.2, 1.0};\nTEMP p, c; ADDRESS a;\n"
        "MOV p, vertex.position;\nMAD p.x, vertex.normal.y, k.z, p.x;\n" PLACE
        "MAD c, vertex.normal, k.x, k.x;\nMAX c, c, k.z;\nEXP c.w, vertex.normal.x;\nMUL c.xyz, c, c.w;\nSLT c.w, c.x, k.x;\nMOV result.color, c;\nMAD result.texcoord[0], vertex.normal, k.x, k.x;\nEND\n")) return 0;
    ball(); glDisable(GL_VERTEX_PROGRAM_ARB); return 1;
}
/* Scalar operations, constants with an address, the second color, and fog */
static int more_program(void) {
    static const float gray[4] = {0.5f, 0.5f, 0.7f, 1};
    deep_view(); glEnable(GL_COLOR_SUM_EXT); glEnable(GL_FOG); glFogi(GL_FOG_MODE, GL_LINEAR); glFogf(GL_FOG_START, 0); glFogf(GL_FOG_END, 1); glFogfv(GL_FOG_COLOR, gray);
    if (!run_program("!!ARBvp1.0\nPARAM m[4] = { state.matrix.mvp };\nPARAM k = {0.5, 3.0, 0.2, 1.0};\n"
        "PARAM t[4] = { {1, 0.2, 0, 1}, {0, 1, 0.2, 1}, {0.2, 0, 1, 1}, {1, 1, 0, 1} };\nTEMP p, c, d, e; ADDRESS a;\nMOV p, vertex.position;\n" PLACE
        "DP3 c.x, vertex.normal, k.xxxw;\nDP3 c.y, vertex.normal, k.zxxw;\nMOV c.w, k.y;\nLIT d, c;\n"
        "ABS c, vertex.normal;\nPOW c.x, c.x, k.y;\nADD c.y, c.y, k.x;\nRSQ c.y, c.y;\nMUL c.y, c.y, k.z;\nRCP c.z, k.y;\n"
        "MAD e.x, vertex.normal.x, k.w, k.w;\nMUL e.x, e.x, 1.9;\nARL a.x, e.x;\nMAD c.xyz, t[a.x], d.y, c;\nMOV c.w, k.w;\nMUL result.color, c, k.x;\n"
        "FRC d.x, vertex.position.x;\nMUL d.x, d.x, k.z;\nMUL result.color.secondary, d.zxyx, k.x;\n"
        "LG2 c.x, k.y;\nEX2 c.x, -c.x;\nMAD result.fogcoord.x, vertex.normal.y, c.x, c.x;\nEND\n")) return 0;
    ball(); glDisable(GL_VERTEX_PROGRAM_ARB); return 1;
}
static int sized_points(void) {
    int n; deep_view();
    if (!run_program("!!ARBvp1.0\nPARAM m[4] = { state.matrix.mvp };\nTEMP p;\nMOV p, vertex.position;\n" PLACE
        "MOV result.color, vertex.color;\nMUL result.pointsize.x, vertex.color.z, 9.0;\nEND\n")) return 0;
    glEnable(GL_VERTEX_PROGRAM_POINT_SIZE_ARB);
    glBegin(GL_POINTS); for (n = 0; n < 9; n++) { glColor4f(1, 0.3f, (n + 1) / 9.0f, 1); glVertex3f(n % 3 - 1, n / 3 - 1, 0); } glEnd();
    glDisable(GL_VERTEX_PROGRAM_POINT_SIZE_ARB); glDisable(GL_VERTEX_PROGRAM_ARB); return 1;
}
static int small_volume(void) {
    unsigned char pixels[16 * 16 * 16 * 4]; int n, level, size;
    flat_view(); texture(GL_TEXTURE_3D, GL_NEAREST, GL_REPEAT);
    glTexParameteri(GL_TEXTURE_3D, GL_TEXTURE_MIN_FILTER, GL_NEAREST_MIPMAP_NEAREST);
    for (level = 0, size = 16; size; level++, size /= 2) {
        for (n = 0; n < size * size * size; n++) { pixels[n * 4] = n % size * 255 / size; pixels[n * 4 + 1] = n / size % size * 255 / size; pixels[n * 4 + 2] = n / size / size * 255 / size; pixels[n * 4 + 3] = 255; }
        glTexImage3D(GL_TEXTURE_3D, level, GL_RGBA8, size, size, size, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels);
    }
    glTexEnvi(GL_TEXTURE_ENV, GL_TEXTURE_ENV_MODE, GL_REPLACE);
    for (n = 0; n < 4; n++) {
        float x = n % 2 * 32, y = n / 2 * 32, many = 1 << n;
        glBegin(GL_QUADS);
        glTexCoord3f(0, 0, 0.3f); glVertex2f(x, y); glTexCoord3f(many, 0, 0.3f); glVertex2f(x + 32, y);
        glTexCoord3f(many, many, 0.3f); glVertex2f(x + 32, y + 32); glTexCoord3f(0, many, 0.3f); glVertex2f(x, y + 32);
        glEnd();
    }
    return 1;
}

static const struct { const char *name; int (*draw)(void); } scenes[] = {
    {"far light", far_light}, {"near light", near_light}, {"cone of light", cone}, {"near viewer", near_viewer},
    {"both sides lit", both_sides}, {"eight lights", many_lights}, {"material from color", material_from_color}, {"shine after texture", shine_after_texture},
    {"second color", second_color}, {"normals of length 1", normals_one}, {"normals rescaled", normals_rescaled}, {"flat, lit", flat_lit},
    {"coords from model", from_model}, {"coords from eye", from_eye}, {"sphere map", from_sphere}, {"cube, reflection", cube_reflection},
    {"cube, normal", cube_normal}, {"texture matrix", moved_coordinates}, {"projected texture", projected}, {"fog, line", fog_line},
    {"fog, e", fog_exp}, {"fog, e squared", fog_exp2}, {"fog from vertices", fog_from_vertices}, {"add", add},
    {"add signed", add_signed}, {"mix", mixed}, {"subtract", subtracted}, {"one minus, twice", turned_scaled},
    {"alpha as color", alpha_as_color}, {"dot3", dot3}, {"dot3 with alpha", dot3_alpha}, {"decal", decal},
    {"blend", blended}, {"luminance", only_light}, {"alpha", only_alpha}, {"luminance, alpha", light_and_alpha},
    {"intensity", intensity}, {"RGB5", bits_16}, {"RGBA4", bits_4444}, {"RGB5 A1", bits_5551},
    {"DXT1", dxt1}, {"DXT1 with alpha", dxt1_alpha}, {"DXT3", dxt3}, {"DXT5", dxt5},
    {"volume", volume}, {"texture of any size", any_size}, {"mirrored", mirrored}, {"three units", three_units},
    {"points", points}, {"points by distance", far_points}, {"wide lines", wide_lines}, {"dashed lines", dashed},
    {"pattern", pattern}, {"faces as lines", as_lines}, {"faces as points", as_points}, {"smooth lines", smooth_lines},
    {"blend minus", blend_minus}, {"blend by colors", blend_colors}, {"clip planes", clipped}, {"numbered corners", numbered},
    {"vertex program", vertex_program}, {"more of programs", more_program}, {"points of a program", sized_points}, {"levels of a volume", small_volume},
};
enum { SCENES = sizeof scenes / sizeof *scenes };

static int only = -1, until, stays;
static unsigned char seen[3][HEIGHT][WIDTH][4];
static char offers[3][SCENES];

/* Everything as OpenGL starts, for each scene */
static void draw_all(int which) {
    int n;
    glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
    glPixelStorei(GL_PACK_ALIGNMENT, 1);
    for (n = 0; n < SCENES; n++) {
        GLenum error;
        if (only >= 0 && (n < only || n > until)) continue;
        glPushAttrib(GL_ALL_ATTRIB_BITS);
        glPushClientAttrib(GL_CLIENT_ALL_ATTRIB_BITS);
        glMatrixMode(GL_TEXTURE); glLoadIdentity();
        glViewport(n % COLUMNS * TILE, n / COLUMNS * TILE, TILE, TILE);
        glScissor(n % COLUMNS * TILE, n / COLUMNS * TILE, TILE, TILE);
        glEnable(GL_SCISSOR_TEST);
        glDisable(GL_DITHER);
        glClearColor(0, 0, 0, 1);
        glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT);
        glColor4f(1, 1, 1, 1);
        offers[which][n] = scenes[n].draw();
        glMatrixMode(GL_TEXTURE); glLoadIdentity();
        glPopClientAttrib();
        glPopAttrib();
        while ((error = glGetError())) printf("    %s: OpenGL's error %x\n", scenes[n].name, error);
    }
    glFinish();
    glReadPixels(0, 0, WIDTH, HEIGHT, GL_RGBA, GL_UNSIGNED_BYTE, seen[which]);
}

/* Apple's renderers without the card: an older one with whole numbers, and one with floats */
static void draw_without_card(int which, int renderer) {
    static unsigned memory[HEIGHT][WIDTH];
    CGLPixelFormatAttribute wanted[] = {kCGLPFAOffScreen, kCGLPFARendererID, renderer, kCGLPFAColorSize, 32, kCGLPFADepthSize, 32, kCGLPFAStencilSize, 8, 0};
    CGLPixelFormatObj format = 0;
    CGLContextObj context = 0, old = CGLGetCurrentContext();
    long count = 0;
    CGLError error = CGLChoosePixelFormat(wanted, &format, (void *)&count);
    if (!format || CGLCreateContext(format, 0, &context) || CGLSetOffScreen(context, WIDTH, HEIGHT, WIDTH * 4, memory)) {
        printf("no renderer %x: %d\n", renderer, error);
        return;
    }
    CGLSetCurrentContext(context);
    printf("and %s, %s\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));
    draw_all(which);
    CGLSetCurrentContext(old);
}

/* How many pixels of a scene differ much, how many a little, and the largest difference */
static void compare(int n, int which, int result[3], unsigned char difference[HEIGHT][WIDTH][4]) {
    int x, y, k;
    result[0] = result[1] = result[2] = 0;
    for (y = 0; y < TILE; y++) for (x = 0; x < TILE; x++) {
        int at_y = n / COLUMNS * TILE + y, at_x = n % COLUMNS * TILE + x, largest = 0;
        for (k = 0; k < 3; k++) {
            int d = abs(seen[0][at_y][at_x][k] - seen[which][at_y][at_x][k]);
            difference[at_y][at_x][k] = d;
            if (d > largest) largest = d;
        }
        result[0] += largest > 24;
        result[1] += largest > 6;
        if (largest > result[2]) result[2] = largest;
    }
}

static void save(void) {
    int which, x, y;
    FILE *file = fopen("/tmp/fixed.ppm", "wb");
    if (!file) return;
    fprintf(file, "P6 %d %d 255\n", WIDTH * 2, HEIGHT);
    for (y = HEIGHT - 1; y >= 0; y--) for (which = 0; which < 2; which++) for (x = 0; x < WIDTH; x++) fwrite(seen[which * 2][y][x], 1, 3, file);
    fclose(file);
}

static void display(void) {
    static unsigned char difference[HEIGHT][WIDTH][4];
    static int is_done;
    int n, y, wrong = 0;
    if (!is_done) {
        is_done = 1;
        printf("%s, %s\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));
        draw_all(0);
        draw_without_card(1, 0x00020200);
        draw_without_card(2, 0x00020400);
        for (n = 0; n < SCENES; n++) {
            int found[3], other[3], is_older;
            if (only >= 0 && (n < only || n > until)) continue;
            if (!offers[0][n]) { printf("%2d %-21s not offered\n", n, scenes[n].name); continue; }
            if (!offers[1][n] && !offers[2][n]) { printf("%2d %-21s only the card\n", n, scenes[n].name); continue; }
            /* Those two are not alike everywhere: the nearer one counts. */
            compare(n, 2, found, difference);
            compare(n, 1, other, difference);
            is_older = offers[1][n] && (!offers[2][n] || other[0] < found[0] || (other[0] == found[0] && other[1] < found[1]));
            if (is_older) {
                memcpy(found, other, sizeof found);
                for (y = 0; y < TILE; y++) memcpy(seen[2][n / COLUMNS * TILE + y][n % COLUMNS * TILE], seen[1][n / COLUMNS * TILE + y][n % COLUMNS * TILE], TILE * 4);
            } else {
                compare(n, 2, other, difference);
            }
            wrong += found[0] > 60;
            printf("%2d %-21s %4d %4d %3d %s\n", n, scenes[n].name, found[0], found[1], found[2], found[0] > 60 ? "DIFFERS" : "");
        }
        printf("%d of %d differ.\n", wrong, SCENES);
        save();
        fflush(stdout);
        if (!stays) exit(wrong != 0);
    }
    glDisable(GL_SCISSOR_TEST);
    glViewport(0, 0, WIDTH * 3 / 2, HEIGHT / 2);
    glClear(GL_COLOR_BUFFER_BIT);
    glMatrixMode(GL_PROJECTION); glLoadIdentity(); glOrtho(0, 3, 0, 1, 0, -1);
    glMatrixMode(GL_MODELVIEW); glLoadIdentity();
    glPixelZoom(0.5f, 0.5f);
    glRasterPos2f(0, 0); glDrawPixels(WIDTH, HEIGHT, GL_RGBA, GL_UNSIGNED_BYTE, seen[0]);
    glRasterPos2f(1, 0); glDrawPixels(WIDTH, HEIGHT, GL_RGBA, GL_UNSIGNED_BYTE, seen[2]);
    glRasterPos2f(2, 0); glDrawPixels(WIDTH, HEIGHT, GL_RGBA, GL_UNSIGNED_BYTE, difference);
    glPixelZoom(1, 1);
    glutSwapBuffers();
}

int main(int count, char **arguments) {
    if (count > 1 && !strcmp(arguments[1], "stay")) stays = 1;
    else if (count > 1) only = until = atoi(arguments[1]);
    if (count > 2 && !stays) until = atoi(arguments[2]);
    glutInit(&count, arguments);
    glutInitDisplayMode(GLUT_RGBA | GLUT_DOUBLE | GLUT_DEPTH | GLUT_STENCIL);
    glutInitWindowSize(WIDTH, HEIGHT);
    glutInitWindowPosition(20, 60);
    glutCreateWindow("Fixed OpenGL");
    glutDisplayFunc(display);
    glutMainLoop();
    return 0;
}
