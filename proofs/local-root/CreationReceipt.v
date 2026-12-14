(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.
(* Counts describe the named row in the graph verified under the publishing
   writer's lock. A stamp includes generation and digest. Recovery, custody
   and injectivity of encoded identities are below this model. *)
Inductive spec := Filesystem | Volume (capacity:nat).
Inductive row := Files (names inodes:nat) | Blocks (capacity chunks:nat).
Definition observed r := match r with
 | Some (Files 0 0)=>Some Filesystem
 | Some (Blocks cap 0)=>Some (Volume cap)
 | _=>None end.
Definition conforms request r := match request,r with
 | Filesystem,Some (Files n i)=>n=0 /\ i=0
 | Volume wanted,Some (Blocks size chunks)=>wanted=size /\ chunks=0
 | _,_=>False end.
Lemma observation_exact req r : observed r=Some req <-> conforms req r.
Proof. destruct r as [[n i|c m]|].
 - destruct n,i,req;cbn;intuition congruence.
 - destruct m,req;cbn;intuition congruence.
 - destruct req;cbn;intuition congruence. Qed.
Definition accept_with {T U V} (both:T->T->T) (same:U->U->T) (shape:V->V->T) published recovered got want := both (same published recovered) (shape got want).
Definition same_spec x y := match x,y with
 | Some Filesystem,Some Filesystem=>true | Some(Volume x),Some(Volume y)=>Nat.eqb x y | _,_=>false end.
Lemma same_spec_exact got want : same_spec got (Some want)=true <-> got=Some want.
Proof. destruct got as [[|a]|],want as [|b];simpl;try(rewrite Nat.eqb_eq);intuition congruence. Qed.
Section Held.
Context {Stamp Id:Type} (same:Stamp->Stamp->bool) (eq_stamp:forall p r,same p r=true <-> p=r).
Definition receipt published id req (view:option(Stamp*(Id->option row))) :=
 match view with Some (s,find)=>if accept_with andb same same_spec published s (observed (find id)) (Some req) then Some s else None | None=>None end.
Theorem receipt_exact published id req view returned : receipt published id req view=Some returned <->
 exists find, view=Some(returned,find) /\ published=returned /\ conforms req (find id).
Proof. destruct view as [[s f]|];unfold receipt,accept_with.
 - destruct (same published s && same_spec (observed (f id)) (Some req)) eqn:E.
   + rewrite andb_true_iff,eq_stamp,same_spec_exact,observation_exact in E;split.
     * intros [= <-];exists f;intuition.
     * intros [g [[= -> _] _]];reflexivity.
   + split;[discriminate|intros [g [[= <- <-] [P R]]]].
     assert(H:same published s && same_spec (observed (f id)) (Some req)=true) by (rewrite andb_true_iff,eq_stamp,same_spec_exact,observation_exact;auto). congruence.
 - split;[discriminate|intros [f [H _]];discriminate]. Qed.
End Held.

(* Delivery begins after exact readback. A failed sink leaves the verified
   identity, shape and root available for a non-success diagnostic. *)
Definition deliver_creation {Id Stamp : Type} (id : Id) (req : spec)
    (verified : Stamp) (written flushed : bool) :=
  if written && flushed then (true, None) else (false, Some (id, req, verified)).

Theorem failed_canonical_creation_receipt_preserves_readback {Id Stamp : Type}
    (id : Id) req (verified : Stamp) written flushed :
  written = false \/ flushed = false ->
  deliver_creation id req verified written flushed = (false, Some (id, req, verified)).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_canonical_creation_receipt_preserves_readback.

From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition code := accept_with (fun a b=>a++" && "++b) (fun a b=>a++" == "++b) (fun a b=>a++" == "++b) "published" "view.stamp()" "observed" "Some(request)".
Set Printing Width 1000.
Redirect "creation-receipt" Eval vm_compute in code.

(* The first stamp confirms writer takeover, not the requested dataset edit.
   If publishing the edit returns an error, a successor can already be visible.
   Its visibility is not an acknowledgment. A successful edit publication also
   needs its own final readback before the command can return a receipt. *)
Section ChangeProgress.
Context {Stamp:Type}.
Inductive publication := Failed (visible:option Stamp) | Published (stamp:Stamp).
Inductive progress := TakeoverOnly (w:Stamp) | UnconfirmedChange (p:Stamp) | ConfirmedChange (p:Stamp).
Definition complete_edit w publication (readback:bool) :=
 match publication with Failed _=>TakeoverOnly w
 | Published p=>if readback then ConfirmedChange p else UnconfirmedChange p end.
Theorem failure_names_only_takeover w visible checked :
 complete_edit w (Failed visible) checked=TakeoverOnly w.
Proof. reflexivity. Qed.
Theorem confirmed_change_exact w pub checked p : complete_edit w pub checked=ConfirmedChange p <-> pub=Published p /\ checked=true.
Proof. destruct pub,checked;cbn;split;intros H;try discriminate;try congruence;intuition congruence. Qed.
End ChangeProgress.
