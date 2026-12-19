// Test-only EDS call surface backed by the host C++ libphonenumber metadata.
// This lets both consumers exercise actual parse/validate/format decisions.
#include <phonenumbers/phonenumber.pb.h>
#include <phonenumbers/phonenumberutil.h>
#include <cstring>
#include <memory>
#include <string>

using i18n::phonenumbers::PhoneNumber;
using i18n::phonenumbers::PhoneNumberUtil;

extern "C" PhoneNumber *e_phone_number_from_string(
    const char *digits, const char *region, void **error) noexcept {
    try {
        auto number = std::make_unique<PhoneNumber>();
        auto *util = PhoneNumberUtil::GetInstance();
        if (error || util->Parse(digits, region, number.get()) != PhoneNumberUtil::NO_PARSING_ERROR ||
            !util->IsValidNumber(*number))
            return nullptr;
        return number.release();
    } catch (...) {
        return nullptr;
    }
}

extern "C" char *e_phone_number_to_string(const PhoneNumber *parsed, int format) noexcept {
    if (format != 0) return nullptr;
    try {
        std::string result;
        PhoneNumberUtil::GetInstance()->Format(*parsed, PhoneNumberUtil::E164, &result);
        return strdup(result.c_str());
    } catch (...) {
        return nullptr;
    }
}

extern "C" void e_phone_number_free(PhoneNumber *parsed) noexcept {
    delete parsed;
}
