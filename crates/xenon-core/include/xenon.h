/* Xenon remote play engine - C API of libxe54.dll
 *
 * Strings returned by the library are owned by it: release them with
 * xenon_free_string.
 */
#ifndef XENON_H
#define XENON_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define XENON_API_MAJOR 1
#define XENON_API_MINOR 0

#define XENON_OK 0
#define XENON_E_INVALID_ARG -1
#define XENON_E_CREATE_FAILED -2
#define XENON_E_PANIC -3

typedef struct xenon_engine xenon_engine;

uint32_t xenon_api_version(void);

int32_t xenon_create(const char *options_json, xenon_engine **out_engine, char **out_error);

int32_t xenon_call(xenon_engine *engine, const char *request_json, char **out_response);

void xenon_free_string(char *text);

void xenon_destroy(xenon_engine *engine);

#ifdef __cplusplus
}
#endif

#endif
