/* Support code linked into every hkl program. */

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <time.h>

typedef struct {
    const uint8_t* ptr;
    int64_t len;
} hkl_str;

void hkl_print_str(hkl_str* text) {
    fwrite(text->ptr, 1, (size_t)text->len, stdout);
}

void hkl_print_int(int64_t value) {
    printf("%lld", (long long)value);
}

void hkl_print_float(double value) {
    printf("%g", value);
}

/* Writes one Unicode scalar value as UTF-8. */
void hkl_print_char(uint32_t c) {
    char out[4];
    size_t n;
    if (c < 0x80) {
        out[0] = (char)c;
        n = 1;
    } else if (c < 0x800) {
        out[0] = (char)(0xC0 | (c >> 6));
        out[1] = (char)(0x80 | (c & 0x3F));
        n = 2;
    } else if (c < 0x10000) {
        out[0] = (char)(0xE0 | (c >> 12));
        out[1] = (char)(0x80 | ((c >> 6) & 0x3F));
        out[2] = (char)(0x80 | (c & 0x3F));
        n = 3;
    } else {
        out[0] = (char)(0xF0 | (c >> 18));
        out[1] = (char)(0x80 | ((c >> 12) & 0x3F));
        out[2] = (char)(0x80 | ((c >> 6) & 0x3F));
        out[3] = (char)(0x80 | (c & 0x3F));
        n = 4;
    }
    fwrite(out, 1, n, stdout);
}

/* Allocations that have not been freed yet. With the environment variable
   HKL_LEAK_CHECK set, a program that ends with any left over says so and exits with
   code 102. */
static int64_t hkl_live = 0;
static bool hkl_stopped = false;
static bool hkl_reporting = false;

static void hkl_report_leaks(void) {
    /* A program that gave up did not get to release what it held. */
    if (hkl_stopped || hkl_live == 0 || getenv("HKL_LEAK_CHECK") == NULL) {
        return;
    }
    fflush(stdout);
    fprintf(stderr, "hkl: %lld allocation(s) were never freed\n", (long long)hkl_live);
    fflush(stderr);
    _Exit(102);
}

/* Stops the program. Exit code 101 means "the program gave up". */
static void hkl_stop(const char* message, size_t len) {
    hkl_stopped = true;
    fflush(stdout);
    fputs("hkl: ", stderr);
    fwrite(message, 1, len, stderr);
    fputc('\n', stderr);
    exit(101);
}

void hkl_panic(hkl_str* message) {
    hkl_stop((const char*)message->ptr, (size_t)message->len);
}

/* Returns `i` if it is a valid index into something of length `len`. */
int64_t hkl_index(int64_t i, int64_t len) {
    if (i < 0 || i >= len) {
        hkl_stop("index out of range", 18);
    }
    return i;
}

/* Checks that `lo..hi` lies inside something of length `len`. */
void hkl_range(int64_t lo, int64_t hi, int64_t len) {
    if (lo < 0 || hi < lo || hi > len) {
        hkl_stop("range out of bounds", 19);
    }
}

void hkl_overflow(void) {
    hkl_stop("a whole number left the range of its type", 41);
}

void hkl_div_zero(void) {
    hkl_stop("division by zero", 16);
}

bool hkl_str_eq(const hkl_str* x, const hkl_str* y) {
    hkl_str a = *x, b = *y;
    return a.len == b.len && memcmp(a.ptr, b.ptr, (size_t)a.len) == 0;
}

int64_t hkl_str_len(hkl_str* text) {
    return text->len;
}

uint8_t hkl_str_byte(hkl_str* text, int64_t index) {
    return text->ptr[hkl_index(index, text->len)];
}

/* A result that is not a number or a pointer is written through `out`: that is how
   hkl calls C. */
void hkl_str_from(hkl_str* out, uint8_t* data, int64_t len) {
    hkl_str text = { data, len };
    *out = text;
}

void* hkl_alloc(int64_t size) {
    void* p = malloc(size > 0 ? (size_t)size : 1);
    if (p == NULL) {
        hkl_stop("out of memory", 13);
    }
    if (!hkl_reporting) {
        hkl_reporting = true;
        atexit(hkl_report_leaks);
    }
    hkl_live += 1;
    return p;
}

void hkl_dealloc(void* p) {
    if (p != NULL) {
        hkl_live -= 1;
    }
    free(p);
}

uint8_t* hkl_mem_alloc(int64_t size) {
    return hkl_alloc(size);
}

uint8_t* hkl_mem_realloc(uint8_t* data, int64_t size) {
    uint8_t* p = realloc(data, size > 0 ? (size_t)size : 1);
    if (p == NULL) {
        hkl_stop("out of memory", 13);
    }
    return p;
}

void hkl_mem_free(uint8_t* data) {
    hkl_dealloc(data);
}

/* The command line, kept for `std::env`. */
static int hkl_argc = 0;
static char** hkl_argv = NULL;

void hkl_set_args(int argc, char** argv) {
    hkl_argc = argc;
    hkl_argv = argv;
}

int64_t hkl_arg_count(void) {
    return hkl_argc;
}

/* All arguments as texts, for a `main` that takes them. The list is made once and
   lives as long as the program. */
hkl_str* hkl_arg_list(void) {
    static hkl_str* list = NULL;
    if (list == NULL) {
        list = malloc(sizeof(hkl_str) * (size_t)(hkl_argc > 0 ? hkl_argc : 1));
        for (int i = 0; i < hkl_argc; i++) {
            list[i].ptr = (const uint8_t*)hkl_argv[i];
            list[i].len = (int64_t)strlen(hkl_argv[i]);
        }
    }
    return list;
}

void hkl_arg(hkl_str* out, int64_t index) {
    const char* word = hkl_argv[hkl_index(index, hkl_argc)];
    hkl_str text = { (const uint8_t*)word, (int64_t)strlen(word) };
    *out = text;
}

/* The order of two texts, byte by byte: negative, zero or positive. */
int64_t hkl_str_cmp(hkl_str* first, hkl_str* second) {
    int64_t shared = first->len < second->len ? first->len : second->len;
    int order = memcmp(first->ptr, second->ptr, (size_t)shared);
    if (order != 0) {
        return order;
    }
    return first->len < second->len ? -1 : (first->len > second->len ? 1 : 0);
}

/* ----- std::io ----- */

void hkl_print_err(hkl_str* text) {
    fflush(stdout);
    fwrite(text->ptr, 1, (size_t)text->len, stderr);
}

static char* hkl_line = NULL;
static int64_t hkl_line_len = 0;
static int64_t hkl_line_cap = 0;

/* Reads one line from the input into a buffer the runtime keeps. Returns its length
   without the line break, or -1 at the end of the input. */
int64_t hkl_line_read(void) {
    hkl_line_len = 0;
    int c = getchar();
    if (c == EOF) {
        return -1;
    }
    while (c != EOF && c != '\n') {
        if (hkl_line_len == hkl_line_cap) {
            hkl_line_cap = hkl_line_cap == 0 ? 128 : hkl_line_cap * 2;
            hkl_line = realloc(hkl_line, (size_t)hkl_line_cap);
            if (hkl_line == NULL) {
                hkl_stop("out of memory", 13);
            }
        }
        hkl_line[hkl_line_len++] = (char)c;
        c = getchar();
    }
    if (hkl_line_len > 0 && hkl_line[hkl_line_len - 1] == '\r') {
        hkl_line_len -= 1;
    }
    return hkl_line_len;
}

void hkl_line_text(hkl_str* out) {
    hkl_str text = { (const uint8_t*)hkl_line, hkl_line_len };
    *out = text;
}

/* ----- std::math ----- */

double hkl_sqrt(double value) { return sqrt(value); }
double hkl_pow(double base, double exponent) { return pow(base, exponent); }
double hkl_floor(double value) { return floor(value); }
double hkl_ceil(double value) { return ceil(value); }
double hkl_round(double value) { return round(value); }

/* ----- std::time ----- */

/* Milliseconds since the start of 1970. */
int64_t hkl_now_ms(void) {
    struct timespec now;
    timespec_get(&now, TIME_UTC);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

/* Milliseconds of processor time this program has used. */
int64_t hkl_cpu_ms(void) {
    return (int64_t)clock() * 1000 / CLOCKS_PER_SEC;
}

/* ----- std::text ----- */

int64_t hkl_float_text(double value, uint8_t* buffer, int64_t size) {
    int written = snprintf((char*)buffer, (size_t)size, "%g", value);
    if (written < 0) {
        return 0;
    }
    return written >= size ? size - 1 : written;
}

/* ----- std::fs ----- */

/* A copy of the text that ends with a zero byte, as C wants file names. */
static char* hkl_c_string(hkl_str* text) {
    char* copy = malloc((size_t)text->len + 1);
    if (copy == NULL) {
        hkl_stop("out of memory", 13);
    }
    memcpy(copy, text->ptr, (size_t)text->len);
    copy[text->len] = 0;
    return copy;
}

/* The size of a file in bytes, or -1 if it cannot be opened. */
int64_t hkl_file_size(hkl_str* path) {
    char* name = hkl_c_string(path);
    FILE* file = fopen(name, "rb");
    free(name);
    if (file == NULL) {
        return -1;
    }
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    fclose(file);
    return size;
}

/* Reads up to `size` bytes. Returns how many were read, or -1. */
int64_t hkl_file_read(hkl_str* path, uint8_t* buffer, int64_t size) {
    char* name = hkl_c_string(path);
    FILE* file = fopen(name, "rb");
    free(name);
    if (file == NULL) {
        return -1;
    }
    size_t got = fread(buffer, 1, (size_t)size, file);
    int failed = ferror(file);
    fclose(file);
    return failed ? -1 : (int64_t)got;
}

/* Replaces the content of a file. Returns 0, or -1 if that failed. */
int64_t hkl_file_write(hkl_str* path, hkl_str* content) {
    char* name = hkl_c_string(path);
    FILE* file = fopen(name, "wb");
    free(name);
    if (file == NULL) {
        return -1;
    }
    size_t written = fwrite(content->ptr, 1, (size_t)content->len, file);
    int closed = fclose(file);
    return written == (size_t)content->len && closed == 0 ? 0 : -1;
}

/* ----- std::process ----- */

void hkl_exit(int64_t code) {
    /* Ending early is a choice: what is still alive is not counted as lost. */
    hkl_stopped = true;
    fflush(stdout);
    exit((int)code);
}

int64_t hkl_system(hkl_str* command) {
    char* line = hkl_c_string(command);
    fflush(stdout);
    int result = system(line);
    free(line);
    return result;
}

/* ----- std::map ----- */

uint64_t hkl_hash_str(hkl_str* text) {
    /* FNV-1a. */
    uint64_t hash = 14695981039346656037ULL;
    for (int64_t i = 0; i < text->len; i++) {
        hash ^= text->ptr[i];
        hash *= 1099511628211ULL;
    }
    return hash;
}

uint64_t hkl_hash_int(int64_t value) {
    /* The finishing step of splitmix64: spreads nearby numbers far apart. */
    uint64_t x = (uint64_t)value;
    x ^= x >> 30;
    x *= 0xbf58476d1ce4e5b9ULL;
    x ^= x >> 27;
    x *= 0x94d049bb133111ebULL;
    x ^= x >> 31;
    return x;
}

/* `error` is the variant of the built-in `Error` enum, in the order it declares them,
   or -1 for another error type. */
void hkl_main_failed(int64_t error) {
    static const char* names[] = { "OutOfMemory", "NotFound", "PermissionDenied", "InvalidArgument", "Io" };
    fflush(stdout);
    if (error >= 0 && error < 5) {
        fprintf(stderr, "hkl: main returned the error %s\n", names[error]);
    } else {
        fputs("hkl: main returned an error\n", stderr);
    }
}
