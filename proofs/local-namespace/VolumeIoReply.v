(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.
Require VolumeReceipt.
(* Only entered after geometry checks. Keep CLI open errors and invalid
   request handling separate from an already dispatched write. *)
Inductive cause := Full | ReadOnly | System (errno:option nat) | Integrity.
Inductive backend := NoSpace | RoFs | Io (errno:option nat).
Definition classify c := match c with Full=>NoSpace|ReadOnly=>RoFs|System n=>Io n|Integrity=>Io None end.
Definition errno b := match b with NoSpace=>28|RoFs=>30|Io (Some n)=>n|Io None=>5 end.
Definition write_reply published verified failure := match VolumeReceipt.settle published verified with VolumeReceipt.Accepted=>None | VolumeReceipt.Fenced=>Some(errno(classify failure)) end.
Theorem integrity_refusal published checked : write_reply published checked Integrity=Some 5 <-> published=false \/ checked=false.
Proof. destruct published,checked;cbn;intuition congruence. Qed.
Lemma other_causes n : errno(classify Full)=28 /\ errno(classify ReadOnly)=30 /\ errno(classify (System (Some n)))=n.
Proof. repeat split. Qed.
