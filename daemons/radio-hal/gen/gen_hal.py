#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Writes src/hal/generated.rs: the binder trait impls of every radio AIDL
interface the service registers, from AOSP's frozen AIDL dumps.

Each request method either delegates to a hand-written inherent method
(`self.h_<name>(...)`, see HANDWRITTEN) or answers at once through its
`<name>Response` with the interface's default error and default values for
the response's other arguments. Methods without a response
(`responseAcknowledgement`) return Ok.

Usage: gen_hal.py <aosp>/hardware/interfaces/radio/aidl/aidl_api > src/hal/generated.rs

Source: the AIDL files only (AOSP, Apache-2.0); no RIL code.
"""

import os
import re
import sys

VERSION = "5"
PKG = "android.hardware.radio"

# (sub-package, interface, Rust struct)
INTERFACES = [
    ("config", "IRadioConfig", "RadioConfig"),
    ("modem", "IRadioModem", "RadioModem"),
    ("sim", "IRadioSim", "RadioSim"),
    ("network", "IRadioNetwork", "RadioNetwork"),
    ("data", "IRadioData", "RadioData"),
    ("messaging", "IRadioMessaging", "RadioMessaging"),
    ("voice", "IRadioVoice", "RadioVoice"),
]

# Requests answered by hand-written code (`h_<name>`), per interface.
HANDWRITTEN = {
    "IRadioConfig": {
        "setResponseFunctions", "getHalDeviceCapabilities", "getNumOfLiveModems",
        "getPhoneCapability", "getSimSlotsStatus",
    },
    "IRadioModem": {
        "setResponseFunctions", "getBasebandVersion", "getImei", "getModemStackStatus",
        "getRadioCapability", "setRadioPower", "requestShutdown",
    },
    "IRadioSim": {
        "setResponseFunctions", "getIccCardStatus", "iccIoForApp", "getImsiForApp",
        "supplyIccPinForApp", "supplyIccPin2ForApp", "supplyIccPukForApp",
        "supplyIccPuk2ForApp", "changeIccPinForApp", "changeIccPin2ForApp",
        "getFacilityLockForApp", "setFacilityLockForApp", "areUiccApplicationsEnabled",
        "iccOpenLogicalChannel", "iccCloseLogicalChannel",
        "iccCloseLogicalChannelWithSessionInfo", "iccTransmitApduLogicalChannel",
        "iccTransmitApduBasicChannel",
    },
    "IRadioNetwork": {
        "setResponseFunctions", "getVoiceRegistrationState", "getDataRegistrationState",
        "getOperator", "getSignalStrength", "setSignalStrengthReportingCriteria",
        "getVoiceRadioTechnology", "getNetworkSelectionMode",
        "getAllowedNetworkTypesBitmap", "getUsageSetting", "setUsageSetting",
    },
    "IRadioData": {
        "setResponseFunctions", "setupDataCall", "deactivateDataCall",
        "getDataCallList", "setDataProfile", "setInitialAttachApn", "setDataAllowed",
        "setUserDataEnabled",
    },
    "IRadioMessaging": {
        "setResponseFunctions", "sendSms", "sendSmsExpectMore",
        "acknowledgeLastIncomingGsmSms", "getSmscAddress", "setSmscAddress",
        "setGsmBroadcastConfig", "setGsmBroadcastActivation", "getGsmBroadcastConfig",
    },
    "IRadioVoice": {
        "setResponseFunctions", "dial", "acceptCall", "rejectCall", "hangup",
        "hangupWaitingOrBackground", "hangupForegroundResumeBackground",
        "getCurrentCalls", "sendDtmf", "startDtmf", "stopDtmf", "sendBurstDtmf",
        "emergencyDial",
    },
}

# Requests answered RadioError NONE with default values: settings the modem
# needs no action for, and lists that are empty (no calls, no data calls,
# no cell info). Everything else answers REQUEST_NOT_SUPPORTED.
SUCCEED = {
    "IRadioConfig": {"setPreferredDataModem", "setNumOfLiveModems"},
    "IRadioModem": {"enableModem", "getHardwareConfig", "sendDeviceState"},
    "IRadioSim": {"enableUiccApplications", "reportStkServiceIsRunning"},
    "IRadioNetwork": {
        "setIndicationFilter", "setCellInfoListRate", "getCellInfoList",
        "setLocationUpdates", "setAllowedNetworkTypesBitmap",
        "setNetworkSelectionModeAutomatic",
    },
    "IRadioData": set(),
    # Android passes its own memory state in each ack's cause; the modem
    # needs no separate report.
    "IRadioMessaging": {"reportSmsMemoryStatus"},
    "IRadioVoice": set(),
}

PRIMITIVES = {
    "int": ("i32", "0"), "long": ("i64", "0"), "boolean": ("bool", "false"),
    "byte": ("i8", "0"), "char": ("u16", "0"), "float": ("f32", "0.0"),
    "double": ("f64", "0.0"),
}
ARRAY_ELEM = {"int": "i32", "long": "i64", "boolean": "bool", "byte": "u8",
              "char": "u16", "float": "f32", "double": "f64", "String": "String"}


def scan_kinds(api):
    """Fully qualified type name -> 'enum' | 'parcelable' | 'union' | 'interface'."""
    kinds = {}
    decl = re.compile(r"^\s*(?:@\S+\s+)*(enum|parcelable|union|interface)\s+(\w+)")
    for sub in os.listdir(api):
        if not sub.startswith(PKG):
            continue
        root = os.path.join(api, sub, VERSION)
        if not os.path.isdir(root):
            continue
        for dirpath, _, files in os.walk(root):
            for f in files:
                if not f.endswith(".aidl"):
                    continue
                pkg = os.path.relpath(dirpath, root).replace(os.sep, ".")
                for line in open(os.path.join(dirpath, f)):
                    m = decl.match(line)
                    if m and m.group(2) == f[:-5]:
                        kinds[pkg + "." + m.group(2)] = m.group(1)
    return kinds


def rust_path(fq):
    pkg, name = fq.rsplit(".", 1)
    crate = pkg.replace(".", "_")
    return "%s::aidl::%s::%s::%s" % (crate, pkg.replace(".", "::"), name, name)


def methods(path):
    """[(name, [(type, name, nullable)])] of the oneway methods in an AIDL dump."""
    out = []
    text = open(path).read()
    for m in re.finditer(r"oneway\s+void\s+(\w+)\s*\(([^)]*)\)\s*;", text):
        params = []
        for p in [x.strip() for x in m.group(2).split(",") if x.strip()]:
            nullable = "@nullable" in p
            p = re.sub(r"@\w+(\([^)]*\))?", "", p).split()
            if p[0] == "in":
                p = p[1:]
            params.append((p[0], p[1], nullable))
        out.append((m.group(1), params))
    return out


def param_type(t, nullable, kinds):
    if t.endswith("[]"):
        e = t[:-2]
        elem = ARRAY_ELEM.get(e) or rust_path(e)
        return ("Option<&[%s]>" if nullable else "&[%s]") % elem
    if t in PRIMITIVES:
        return PRIMITIVES[t][0]
    if t == "String":
        return "Option<&str>" if nullable else "&str"
    k = kinds[t]
    if k == "enum":
        return rust_path(t)
    if k == "interface":
        return "&binder::Strong<dyn %s>" % rust_path(t)
    return ("Option<&%s>" if nullable else "&%s") % rust_path(t)


def default_arg(t, nullable, kinds):
    if nullable:
        return "None"
    if t.endswith("[]"):
        return "&[]"
    if t in PRIMITIVES:
        return PRIMITIVES[t][1]
    if t == "String":
        return '""'
    if kinds[t] == "enum":
        return "Default::default()"
    return "&Default::default()"


def main():
    api = sys.argv[1]
    kinds = scan_kinds(api)
    out = [
        "// SPDX-License-Identifier: Apache-2.0",
        "",
        "// @generated by gen/gen_hal.py from AOSP hardware/interfaces/radio/aidl/",
        "// aidl_api/*/%s. Do not edit; change the generator and run it again." % VERSION,
        "",
        "#![allow(non_snake_case, unused_variables, deprecated, clippy::all)]",
        "",
        "use super::*;",
        "",
    ]
    for sub, iface, struct in INTERFACES:
        d = os.path.join(api, "%s.%s" % (PKG, sub), VERSION, *PKG.split("."), sub)
        reqs = methods(os.path.join(d, iface + ".aidl"))
        resps = dict(methods(os.path.join(d, iface + "Response.aidl")))
        trait = rust_path("%s.%s.%s" % (PKG, sub, iface))
        out.append("impl binder::Interface for %s {}" % struct)
        out.append("")
        out.append("impl %s for %s {" % (trait, struct))
        for name, params in reqs:
            args = ["&self"] + ["_arg_%s: %s" % (n, param_type(t, nl, kinds))
                                for t, n, nl in params]
            out.append("    fn r#%s(%s) -> binder::Result<()> {" % (name, ", ".join(args)))
            if name in HANDWRITTEN[iface]:
                out.append("        self.h_%s(%s)" % (
                    name, ", ".join("_arg_" + n for _, n, _ in params)))
            elif name + "Response" not in resps:
                out.append("        Ok(())")
            else:
                rparams = resps[name + "Response"]
                err = "NONE" if name in SUCCEED[iface] else "REQUEST_NOT_SUPPORTED"
                rest = "".join(", " + default_arg(t, nl, kinds) for t, _, nl in rparams[1:])
                out.append("        self.respond(|r| r.r#%sResponse(&info(_arg_serial, error::%s)%s))"
                           % (name, err, rest))
            out.append("    }")
        out.append("}")
        out.append("")
        missing = HANDWRITTEN[iface] - {n for n, _ in reqs}
        missing |= SUCCEED[iface] - {n for n, _ in reqs}
        if missing:
            sys.exit("%s has no %s" % (iface, sorted(missing)))
    sys.stdout.write("\n".join(out))


if __name__ == "__main__":
    main()
