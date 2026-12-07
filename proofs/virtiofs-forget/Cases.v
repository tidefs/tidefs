(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Strings.String.
From TideGuest Require Import Forget.
Local Open Scope N_scope.
Definition choose (mask bit yes no:N) := if N.testbit mask bit then no else yes.
Definition sample mask := I (choose mask 0 0 2) (choose mask 1 48 49)
 (choose mask 2 48 47) (choose mask 3 2 1) (choose mask 4 0 1)
 (choose mask 5 72623859790382856 0) (choose mask 6 1 0).
Open Scope string_scope.
Set Printing Width 1000.
Redirect "forget-cases" Eval vm_compute in (String.concat "" (List.map (fun k=>if accept (sample (N.of_nat k)) then "A" else "X") (seq 0 128))).
