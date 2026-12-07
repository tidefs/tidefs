(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import PinBinding.
Local Open Scope string_scope.
Definition arm action := match action with Linked=>"Ok(PinBinding::Linked)"
 | Reject=>"Err(Error::InvalidNamespace)" | InspectDetached=>"detached_pin(reader, id, inode, pin, generation, frontier)" end.
Definition render := "match (current.map(|p| *p == pin), writer) {
    (Some(true), _) => " ++ arm (classify (Some true) false) ++ ",
    (Some(false), _) => " ++ arm (classify (Some false) true) ++ ",
    (None, None) => " ++ arm (classify None false) ++ ",
    (None, Some((generation, frontier))) => " ++ arm (classify None true) ++ ",
}".
Set Printing Width 2000.
Redirect "pin-binding" Eval vm_compute in render.
