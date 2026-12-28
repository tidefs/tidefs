(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive phase := PrivateInstall | Paid | Selecting.
Inductive disposition := Returned | Fence.

(* Obtaining the admission gate excludes any new selector until the
   exact terminal and the private reservation have been returned. *)
Definition dispose (p : phase) (live gate cut terminal : bool) :=
  if live then
    match p with
    | PrivateInstall => if gate && negb cut && terminal then Returned else Fence
    | Paid => Returned
    | Selecting => Fence
    end
  else Fence.

Theorem no_return_during_selection live gate cut terminal :
  dispose Selecting live gate cut terminal = Fence.
Proof. destruct live; reflexivity. Qed.

Theorem returned_install_has_exact_custody live gate cut terminal :
  dispose PrivateInstall live gate cut terminal = Returned ->
  live = true /\ gate = true /\ cut = false /\ terminal = true.
Proof. destruct live, gate, cut, terminal; simpl; intuition discriminate. Qed.

Theorem known_private_terminal_does_not_need_an_owner :
  dispose PrivateInstall true true false true = Returned.
Proof. reflexivity. Qed.
