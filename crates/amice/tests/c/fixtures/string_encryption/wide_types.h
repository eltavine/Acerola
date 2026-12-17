#pragma once

#if __has_include(<uchar.h>)
#include <uchar.h>
#else
// Some macOS SDKs omit uchar.h. Match Clang's literal element types.
typedef __CHAR16_TYPE__ char16_t;
typedef __CHAR32_TYPE__ char32_t;
#endif
