(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.
Require Import RootPublication WriterSchedule.
Import ListNotations.
(* Primary readback is current. Do not acknowledge on the strength of the
   earlier backup receipt if writing the primary damaged the backup. *)
Definition program := publication ++ [(Backup,Readback)].
Definition cut_at t po bo := observed_cut t (stopped program t) po bo.
Theorem reviewed_cut d g t po bo : forall p c,image d g (stopped program t) po bo p c=publish d g (cut_at t po bo) p c.
Proof. unfold cut_at;destruct t as [n|n|];try counters n;try destruct n;intros p c;unfold image,publish,replace;destruct (Bool.eqb p (Nat.odd g)),c;reflexivity. Qed.
Theorem final_observations : skipn 5 program=[(Primary,Readback);(Backup,Readback)]. Proof. reflexivity. Qed.
(* Exact observations, even on an already inconsistent pair: the final
   suffix contains no writes or flushes. A failed read is not equality. *)
Definition check_pair {A} (eqd:forall x y:A,{x=y}+{x<>y}) (expected:A) (read:copy->option A) :=
 forallb (fun cmd=>match read (fst cmd) with Some bytes=>if eqd bytes expected then true else false|None=>false end) (skipn 5 program).
Theorem pair_exact {A} eqd (expected:A) read : check_pair eqd expected read=true <-> forall c,read c=Some expected.
Proof. unfold check_pair;rewrite final_observations;cbn [forallb fst];rewrite Bool.andb_true_iff,Bool.andb_true_r.
 assert (One:forall c,(match read c with Some bytes=>if eqd bytes expected then true else false|None=>false end)=true <-> read c=Some expected).
 { intro c;destruct (read c) as [x|];try destruct (eqd x expected);intuition congruence. }
 rewrite !One;split;[intros [P B] [];assumption|auto]. Qed.
(* Only the final two observations must describe one quiescent medium. The
   earlier write/flush replies cannot discharge either equality. *)
Theorem ack_iff {A} eqd (expected:A) read (prefix:list bool) :
 (forallb (fun x=>x) prefix && check_pair eqd expected read)%bool=true <-> Forall (fun ok=>ok=true) prefix /\ forall c,read c=Some expected.
Proof. rewrite Bool.andb_true_iff,pair_exact,forallb_forall,Forall_forall;reflexivity. Qed.
