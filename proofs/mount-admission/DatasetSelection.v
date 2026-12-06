(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
(* The caller has already selected one of the two supported mount modes. *)
Inductive mode := View | Edit.
Import ListNotations.

(* The recovered catalog maps exact dataset IDs to entries. A filesystem
   carries its root object and whether on-media inode 1 collides with FUSE's
   synthetic root. Neither reachability nor disk decoding is assumed proved
   by this selection theorem. No fallback to a different ID or older root. *)
Inductive problem := Missing | OtherKind | RootCollision.
Inductive entry (A:Type) := Other | Fs (has_root:bool) (object:A).
Arguments Other {A}. Arguments Fs {A}.
Inductive result (A:Type) := Refuse (p:problem) | Allow (v:A).
Arguments Refuse {A}. Arguments Allow {A}.
Definition select {A} (e:option (entry A)) : result A := match e with
| None=>Refuse Missing | Some Other=>Refuse OtherKind
| Some (Fs true _)=>Refuse RootCollision | Some (Fs false obj)=>Allow obj end.
Theorem selected_exact {I A} (c:I->option(entry A)) id obj :
  select (c id)=Allow obj <-> c id=Some(Fs false obj).
Proof. destruct (c id) as [[|[] x]|]; simpl; intuition congruence. Qed.

(* Composition after verified catalog recovery under the existing claim. Its
   initial sync can settle earlier I/O. Model only starting this request's
   own mutation, not that no kernel I/O ever occurs on a refused request. *)
Inductive action := ExposeReader | StartTakeover.
Definition continue {A B} (r:result A) (f:A->list action * B) := match r with
| Refuse p => ([],Refuse p) | Allow v => let '(trace,b):=f v in (trace,Allow b) end.
Definition mount {A} m (e:option(entry A)) := continue (select e) (fun x =>
  ([match m with View=>ExposeReader | Edit=>StartTakeover end],x)).
Theorem refusal_no_effect {A B} (r:result A) (f:A->list action * B) p :
  r=Refuse p -> continue r f=([],Refuse p).
Proof. now intros ->. Qed.
Theorem takeover_exact {I A} (c:I->option(entry A)) id m obj :
  mount m (c id)=([StartTakeover],Allow obj) <-> m=Edit /\ c id=Some(Fs false obj).
Proof. destruct m; destruct (c id) as [[|[] x]|]; cbn; intuition congruence. Qed.
Theorem reasons_exact {A} (e:option(entry A)) m p : mount m e=([],Refuse p) <->
  (e=None /\ p=Missing) \/ (e=Some Other /\ p=OtherKind) \/
  (exists x,e=Some(Fs true x) /\ p=RootCollision).
Proof. destruct m; destruct e as [[|[] x]|]; destruct p; cbn; split; intros H;
  repeat match goal with H:_\/_ |- _ => destruct H | H:exists _,_ |- _=>destruct H | H:_/\_ |- _ =>destruct H end;
  try congruence; eauto 8.
Qed.
