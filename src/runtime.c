/* Support code linked into every hkl program. */

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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

bool hkl_str_eq(hkl_str a, hkl_str b) {
    return a.len == b.len && memcmp(a.ptr, b.ptr, (size_t)a.len) == 0;
}

int64_t hkl_str_len(hkl_str* text) {
    return text->len;
}

uint8_t hkl_str_byte(hkl_str* text, int64_t index) {
    return text->ptr[hkl_index(index, text->len)];
}

hkl_str hkl_str_from(uint8_t* data, int64_t len) {
    hkl_str text = { data, len };
    return text;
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

void hkl_main_failed(void) {
    fflush(stdout);
    fputs("hkl: main returned an error\n", stderr);
}
