(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith.
Import ListNotations.
(* A deferred caller-supplied data address is not owned by this dispatcher.
   The model's byte ranges are offsets in a file, not user addresses. *)
Inductive operation := Read | Write | Flush | Discard | WriteZeroes.
Inductive request := Fsync | Punch (offset length:N) | Zero (offset length:N).
Definition classify op off len := match op with
| Read | Write => None | Flush => Some Fsync
| Discard => Some (Punch off len) | WriteZeroes => Some (Zero off len) end.
Definition borrows_buffer op := match op with Read | Write => true | _ => false end.
Theorem admitted_exact op off len : (exists r, classify op off len = Some r) <-> borrows_buffer op = false.
Proof. destruct op; cbn; split; try (intros [r H]; discriminate); try discriminate;
 intros; eauto. Qed.
Definition decode r := match r with Fsync=>(Flush,None) | Punch o n=>(Discard,Some (o,n)) | Zero o n=>(WriteZeroes,Some (o,n)) end.
Theorem operation_and_range op off len r : classify op off len=Some r ->
 decode r=(op,match op with Flush=>None | _=>Some (off,len) end).
Proof. destruct op; simpl; intros H; inversion H; reflexivity. Qed.

(* The blocking consumer owns the next completion only on an empty ring.
   Outstanding means queued, submitted, or completed but not yet reaped. *)
Definition may_start_blocking (empty:bool) := empty.
Definition start_blocking (tags:list N) (next:N) :=
 if may_start_blocking (match tags with []=>true | _=>false end)
 then (true,[next]) else (false,tags).
Theorem blocking_exclusive tags next ledger :
 start_blocking tags next=(true,ledger) <-> tags=[] /\ ledger=[next].
Proof. destruct tags; cbn; split; intros H; try discriminate; firstorder congruence. Qed.
Theorem blocking_refusal_untouched tag rest next :
 start_blocking (tag::rest) next=(false,tag::rest).
Proof. reflexivity. Qed.

(* The cursor is only a candidate, even after u64 wrap. The ledger contains
   operation kinds, not kernel-side completion or storage facts. *)
Inductive admission := Busy | TryPush.
Definition admit (occupied:bool) := if occupied then Busy else TryPush.
Definition ledger := N -> option operation.
Definition occupied (owners:ledger) tag := match owners tag with Some _=>true | None=>false end.
Definition put (owners:ledger) key (v:option operation) : ledger :=
 fun k=>if N.eqb k key then v else owners k.
Inductive status := Collision | Full | Queued.
Definition stage (owners:ledger) tag op (push:bool) :=
 match admit (occupied owners tag) with
 | Busy=>(Collision,owners)
 | TryPush=>if push then (Queued,put owners tag (Some op)) else (Full,owners)
 end.
Lemma live_tag_refuses owners t old op p : owners t=Some old -> stage owners t op p=(Collision,owners).
Proof. unfold stage,occupied; intros ->; reflexivity. Qed.
Lemma failed_push_untouched owners t op : owners t=None -> stage owners t op false=(Full,owners).
Proof. unfold stage,occupied; intros ->; reflexivity. Qed.
Lemma queued_exact owners t op p : fst (stage owners t op p)=Queued <-> owners t=None /\ p=true.
Proof. unfold stage,occupied; destruct (owners t),p; simpl; intuition congruence. Qed.
Definition reap (owners:ledger) t := (owners t,put owners t None).
Theorem queued_reaps_its_owner owners t op next : stage owners t op true=(Queued,next) ->
 fst (reap next t)=Some op /\ (forall k, snd (reap next t) k=owners k).
Proof. unfold stage,occupied; destruct (owners t) eqn:E; intros H; inversion H; subst;
 unfold reap,put; simpl; rewrite N.eqb_refl; split; [reflexivity|].
 intro k; destruct (N.eqb_spec k t); subst; congruence. Qed.
