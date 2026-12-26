/* SPDX-License-Identifier: GPL-2.0-only */
/* One Internet definition for a confirmed return. The event tuple is
 * short-lived service metadata. It contains no subscriber identity. */
#ifndef A22X_PRIMARY_OPEN_H
#define A22X_PRIMARY_OPEN_H

#include "d17_home.h"

#define PRIMARY_PAIR_BYTES 128
#define PRIMARY_NAME_BYTES 100

struct primary_open {
	struct home_card cards[2];
	unsigned char type;
	char name[PRIMARY_NAME_BYTES];
};

/* The old single-word return is a separate command. Accept exactly the
 * four tokens emitted by the session client, with no trailing fields. */
static inline int primary_words(char *cmd, size_t len, char *words[3])
{
	char *p;
	unsigned int i;

	if (len < 3 || cmd[0] != '0' || cmd[1] != ' ' || memchr(cmd, 0, len))
		return 0;
	p = cmd + 2;
	for (i = 0; i < 3; i++) {
		words[i] = strsep(&p, " ");
		if (!words[i] || !words[i][0])
			return 0;
	}
	return !p;
}

static inline int primary_pair_valid(const struct home_card cards[2])
{
	return home_valid(&cards[0]) && home_valid(&cards[1]) &&
		cards[0].channel == 193U && cards[1].channel == 195U &&
		cards[0].owner == cards[1].owner &&
		cards[0].run_ns == cards[1].run_ns && cards[0].run_ns != ~0ULL;
}

static inline int primary_pair_token(char out[PRIMARY_PAIR_BYTES],
				     const struct home_card cards[2])
{
	int n;

	if (!primary_pair_valid(cards))
		return 0;
	n = snprintf(out, PRIMARY_PAIR_BYTES, "%llu/%u/%llu/%llu/%llu/%llu",
		     cards[0].run_ns, cards[0].owner, cards[0].epoch,
		     cards[0].card_event, cards[1].epoch, cards[1].card_event);
	return n > 0 && n < PRIMARY_PAIR_BYTES;
}

static inline int primary_name_valid(const char *s)
{
	unsigned int i, label = 0;

	for (i = 0; i < PRIMARY_NAME_BYTES; i++) {
		unsigned char c = s[i];

		if (!c || c == '.') {
			if (!label || s[i - 1] == '-')
				return 0;
			if (!c)
				return 1;
			label = 0;
			continue;
		}
		if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
		      (c >= '0' && c <= '9') || (label && c == '-')))
			return 0;
		if (++label > 63)
			return 0;
	}
	return 0;
}

static inline int primary_prepare(struct primary_open *out,
				  const struct home_card cards[2],
				  const char *type, const char *name, const char *pair)
{
	struct primary_open next = { 0 };
	char expected[PRIMARY_PAIR_BYTES];

	if (!primary_pair_token(expected, cards) || strcmp(pair, expected) ||
	    !primary_name_valid(name))
		return 0;
	if (!strcmp(type, "ip"))
		next.type = 2;
	else if (!strcmp(type, "ipv6"))
		next.type = 5;
	else if (!strcmp(type, "ipv4v6"))
		next.type = 6;
	else
		return 0;
	memcpy(next.name, name, strlen(name) + 1);
	next.cards[0] = cards[0];
	next.cards[1] = cards[1];
	*out = next;
	return 1;
}

static inline int primary_unchanged(const struct primary_open *p,
				    const struct home_card now[2])
{
	return p->type && primary_pair_valid(now) &&
		home_same_card(&p->cards[0], &now[0]) &&
		home_same_card(&p->cards[1], &now[1]);
}

/* Restrict this path to an untouched network-default primary frame pair.
 * The activation (including its authentication fields) is never replaced. */
static inline int primary_untouched(const unsigned char *def,
				    const unsigned char *act, unsigned int set,
				    unsigned int pending, unsigned int reopen)
{
	unsigned int i;

	if (set || pending || reopen || def[1] != 1 || def[2] != 6 ||
	    act[1] != 1 || act[2] || act[238])
		return 0;
	for (i = 0; i < PRIMARY_NAME_BYTES; i++)
		if (def[3 + i] || act[6 + i] || act[106 + i])
			return 0;
	return 1;
}

static inline void primary_definition(unsigned char *dst, const unsigned char *src,
				      unsigned int size, const struct primary_open *p)
{
	memcpy(dst, src, size);
	dst[2] = p->type;
	memcpy(dst + 3, p->name, sizeof(p->name));
}
#endif
