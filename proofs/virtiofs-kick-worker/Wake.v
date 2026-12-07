(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia Strings.String List.
Import ListNotations.
(* Abstract counters: posts publish a descriptor before signaling; a counter
   that was read stays logically owned by the worker until another scan. *)
Record st := S { jobs:nat; promised:bool; latched:bool; scan:bool }.
Definition covered s := jobs s>0 -> promised s=true \/ latched s=true \/ scan s=true.
Inductive event := Post | Kick | TakeKick | Visit.
Definition step s e := match e with
 | Post=>S (Datatypes.S(jobs s)) true (latched s) (scan s)
 | Kick=>S (jobs s) false true (scan s)
 | TakeKick=>if latched s then S (jobs s) (promised s) false true else s
 | Visit=>if scan s then match jobs s with
     | 0=>S 0 (promised s) (latched s) false
     | Datatypes.S k=>S k (promised s) (latched s) true end else s end.
Theorem step_preserves s e : covered s -> covered (step s e).
Proof. destruct s as [n p l a],e;unfold covered;cbn;destruct n,p,l,a;cbn;intuition lia. Qed.
Inductive reachable : st->Prop := start : forall n, reachable (S n false false true)
 | move : forall s e, reachable s -> reachable(step s e).
Theorem no_lost_kick s : reachable s -> jobs s>0 -> promised s=false -> scan s=false -> latched s=true.
Proof. intros R. assert (C:covered s). { induction R;[unfold covered;cbn;auto|now apply step_preserves]. } unfold covered in C;intuition congruence. Qed.
Theorem one_kick_drains_backlog n : jobs (Nat.iter n (fun s=>step s Visit) (S n false false true))=0.
Proof.
 induction n as [|n IH];[reflexivity|]. rewrite Nat.iter_succ_r;exact IH.
Qed.
(* A control stop observed by poll wins even if a data kick is readable or
   the previous visit made progress. Waiting is permitted only with no work hint. *)
Inductive choice := Stop | Serve | Wait.
Definition choose stop again h r := if stop:bool then Stop else if again || h || r then Serve else Wait.
Theorem stop_wins a h r : choose true a h r=Stop. Proof. reflexivity. Qed.
Theorem wait_exact s a h r : choose s a h r=Wait <-> s=false /\ a=false /\ h=false /\ r=false.
Proof. destruct s,a,h,r;cbn;intuition discriminate. Qed.
Inductive hint := Rescan | HighKick | NormalKick.
Definition value (a h r:bool) t := match t with Rescan=>a|HighKick=>h|NormalKick=>r end.
Definition hints := [Rescan;HighKick;NormalKick].
Definition program (s a h r:bool) := if s then Stop else if existsb (value a h r) hints then Serve else Wait.
Theorem decision_exact s a h r : program s a h r=choose s a h r.
Proof. destruct s,a,h,r;reflexivity. Qed.
Open Scope string_scope.
Definition name t := match t with Rescan=>"again"|HighKick=>"high"|NormalKick=>"normal" end.
Set Printing Width 1000.
Redirect "wake" Eval vm_compute in ("if stop { Next::Stop } else if " ++ String.concat " || " (List.map name hints) ++ " { Next::Serve } else { Next::Wait }").
