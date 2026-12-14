(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

Section MountedView.
Context {State Entry : Type}.

(* The recovered root and selected prefix are separate inputs. None is an
   unreadable or unverifiable prefix, not a verified empty selection. A
   root-only carrier cannot expose a prefix it has no observer for. The
   returned view is volatile; admission never changes the member. *)
Definition admit (root : State) (decoded : option (list Entry)) : option State :=
  match decoded with
  | Some nil => Some root
  | _ => None
  end.

Theorem mounted_root_requires_verified_empty_prefix root decoded view :
  admit root decoded = Some view -> decoded = Some nil /\ view = root.
Proof.
  destruct decoded as [[|entry rest]|]; simpl; try discriminate.
  now injection 1 as <-.
Qed.

Theorem no_stale_mount_on_selected_or_unknown_prefix root entry rest :
  admit root (Some (entry :: rest)) = None /\ admit root None = None.
Proof. split; reflexivity. Qed.

Theorem clean_mount_serves_exact_committed_root root :
  admit root (Some nil) = Some root.
Proof. reflexivity. Qed.
End MountedView.

Print Assumptions mounted_root_requires_verified_empty_prefix.
Print Assumptions no_stale_mount_on_selected_or_unknown_prefix.
Print Assumptions clean_mount_serves_exact_committed_root.
