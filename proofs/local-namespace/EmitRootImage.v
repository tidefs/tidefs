(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require RootImage.
Local Open Scope string_scope.
Definition rel := RootImage.relative_with (fun a b=>"("++a++" + "++b++")")
 (fun a b=>a++" * "++b) (fun a b=>a++" % "++b) "1" "2" "BLOCK" "generation".
Definition code := let '(p,b) := RootImage.places_with (fun a b=>a++" + "++b) "layout.backup()" "rel" in
 "{ let rel = "++rel++"; ["++p++", "++b++"] }".
Set Printing Width 1000.
Redirect "root-offsets" Eval vm_compute in code.
