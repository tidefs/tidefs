(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require DetachedPin.
Local Open Scope string_scope.
Definition both (a b:string) := a ++ " && " ++ b.
Definition use_condition := DetachedPin.may_use both "at.generation <= head.generation" "self.file.root == root".
Definition install_condition := DetachedPin.may_install both "pin.seal.is_none()" "pin.file.root == root".
Definition gate := "match (linked, self.seal) {
    (true, None) => Ok(()),
    (false, Some((at, root))) if " ++ use_condition ++ " => Ok(()),
    _ => Err(Error::InvalidNamespace),
}".
Definition install := "if let Some(root) = cut {
    for pin in self.pins.values_mut() {
        if " ++ install_condition ++ " {
            pin.seal = Some((stamp, root));
        }
    }
}".
Set Printing Width 2000.
Redirect "detached-gate" Eval vm_compute in gate.
Redirect "detached-install" Eval vm_compute in install.
