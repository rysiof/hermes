#ifndef _CTYPE_H
#define _CTYPE_H

#include <hermes/_cdefs.h>

__HERMES_BEGIN_DECLS

/* The "C" locale, which is the only one. */
int isalnum(int c);
int isalpha(int c);
int isascii(int c);
int isblank(int c);
int iscntrl(int c);
int isdigit(int c);
int isgraph(int c);
int islower(int c);
int isprint(int c);
int ispunct(int c);
int isspace(int c);
int isupper(int c);
int isxdigit(int c);
int tolower(int c);
int toupper(int c);
int toascii(int c);

__HERMES_END_DECLS

#endif
