(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive lane := Read | Write | Barrier | Maintenance.
Inductive operation := Regular | Wide | Window.
Definition limit op := match op with Wide => 1056768 | _ => 524288 end.
Definition allowed l op := match l, op with Read, Wide => true | _, Wide => false | _, _ => true end.

Inductive state := Idle | Reserved | Primary | Mate | Verified | Resident | Fenced.
Inductive step : state -> state -> Prop :=
| reserve : step Idle Reserved
| post_primary : step Reserved Primary
| post_mate : step Primary Mate
| verify_single : step Primary Verified
| verify_pair : step Mate Verified
| reprice_resident : step Verified Resident
| release_verified : step Verified Idle
| before_send : step Reserved Idle
| abandon s : step s Fenced.

Definition has_wide_debit s := match s with Reserved | Primary | Mate | Verified => true | _ => false end.
Definition can_deliver s := match s with Verified | Resident => true | _ => false end.

Theorem only_read_admits_wide l : allowed l Wide = true -> l = Read.
Proof. destruct l; cbn; congruence. Qed.
Theorem ordinary_window_size_unchanged : limit Window = limit Regular.
Proof. reflexivity. Qed.
Theorem mirror_keeps_same_wide_debit : has_wide_debit Primary = true /\ has_wide_debit Mate = true.
Proof. split; reflexivity. Qed.
Theorem resident_follows_verified_result s : step s Resident -> s = Verified.
Proof. intro H. inversion H. reflexivity. Qed.
Theorem unknown_cannot_deliver : can_deliver Fenced = false.
Proof. reflexivity. Qed.
Print Assumptions only_read_admits_wide.
Print Assumptions ordinary_window_size_unchanged.
Print Assumptions mirror_keeps_same_wide_debit.
Print Assumptions resident_follows_verified_result.
Print Assumptions unknown_cannot_deliver.
