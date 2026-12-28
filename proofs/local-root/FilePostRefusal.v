(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive answer := Ineligible | NoPort | Posted | Unknown.
Inductive continuation := Guarded | KeepPrepared | CollectOriginal | Fence | Expire.
Definition resume (a : answer) (expired : bool) :=
  match a with
  | Ineligible => Guarded
  | NoPort => if expired then Expire else KeepPrepared
  | Posted => CollectOriginal
  | Unknown => Fence
  end.

Theorem no_fallback_on_port_exhaustion expired : resume NoPort expired <> Guarded.
Proof. destruct expired; discriminate. Qed.
Theorem port_exhaustion_keeps_original_preparation : resume NoPort false = KeepPrepared.
Proof. reflexivity. Qed.
Theorem selection_cannot_be_retried elapsed : resume Posted elapsed = CollectOriginal.
Proof. reflexivity. Qed.
