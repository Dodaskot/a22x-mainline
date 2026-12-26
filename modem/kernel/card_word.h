/* SPDX-License-Identifier: GPL-2.0-only */
/* What a report about a card says, for both observers and both slots.
 *
 * As the stock RIL does it: the newest report counts, whatever came before
 * it. INIT_COMPLETE is READY there. The type of a card says nothing about its
 * state, only that no type means no card. */
#ifndef A22X_CARD_WORD_H
#define A22X_CARD_WORD_H

enum card_word {
	CARD_SAME,	/* nothing about the state */
	CARD_READY, CARD_ABSENT, CARD_ERROR, CARD_LOCK, CARD_OTHER,
	CARD_USED	/* READY, unless a report has said something else */
};

/* 0501, SEC_PIN_STATUS */
static inline enum card_word card_status_word(unsigned int code)
{
	switch (code) {
	case 0: case 0x82:		/* INIT_COMPLETE */
		return CARD_READY;
	case 0x80: case 0x90:
		return CARD_ABSENT;
	case 0x81:
		return CARD_ERROR;
	case 0x83:			/* phone book read: only of a ready card */
		return CARD_USED;
	case 2: case 0x8c: case 0x8f: case 0x91:	/* no profile, internal */
		return CARD_OTHER;
	}
	return code < 0x10 ? CARD_LOCK : CARD_SAME;
}

/* 0507: 1 to 4 are the kinds of cards. */
static inline enum card_word card_type_word(unsigned int type)
{
	return type >= 1 && type <= 4 ? CARD_SAME : CARD_ABSENT;
}
#endif
