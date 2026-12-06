(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Lists.List.
Import ListNotations.

(* After CLI parsing, before path resolution or opening media. Exceptions
   represent non-default settings rather than the spelling of argv. *)
Inductive mode := View | Edit.
Inductive rejection := Remote | Options | Paths.
Inductive decision := Reject (why : rejection) | Allow (m : mode).
Record request := Req { read_only : bool; editing : bool; remote : bool;
                         extra : bool; single : bool }.
Inductive question := IsRemote | HasExtras | ExclusiveMode | SingleDevice | WantsEdit.
Definition answer q r := match q with IsRemote => remote r | HasExtras => extra r
  | ExclusiveMode => xorb (read_only r) (editing r) | SingleDevice => single r
  | WantsEdit => editing r end.
Inductive rule := Yield (d : decision) | Branch (q : question) (yes no : rule).
Definition policy := Branch IsRemote (Yield (Reject Remote))
  (Branch HasExtras (Yield (Reject Options))
  (Branch ExclusiveMode (Branch SingleDevice (Branch WantsEdit (Yield (Allow Edit))
      (Yield (Allow View))) (Yield (Reject Paths))) (Yield (Reject Options)))).
Fixpoint decide tree r := match tree with Yield d => d | Branch q a b =>
  if answer q r then decide a r else decide b r end.
Definition choose := decide policy.
Inductive permits_request : request -> mode -> Prop :=
| view_only : permits_request (Req true false false false true) View
| edit_only : permits_request (Req false true false false true) Edit.
Theorem choice_exact r m : choose r = Allow m <-> permits_request r m.
Proof. split; [destruct r as [v w c x p]; destruct v,w,c,x,p; cbv; intros H; inversion H; constructor
  | intros H; destruct H; reflexivity]. Qed.

Inductive opener := ReadNamespace | WriteNamespace.
Inductive fuse_mode := KernelRO | KernelRW.
Definition dispatch m := match m with View => (ReadNamespace,KernelRO) | Edit => (WriteNamespace,KernelRW) end.
Definition write_op o := match o with ReadNamespace => false | WriteNamespace => true end.
Definition attempt r := match choose r with Reject _ => [] | Allow m => [fst (dispatch m)] end.
Theorem rejected_no_open r why : choose r = Reject why -> attempt r = [].
Proof. intro H; unfold attempt; now rewrite H. Qed.
Theorem open_exact r : (attempt r = [WriteNamespace] <-> permits_request r Edit) /\
  (attempt r = [ReadNamespace] <-> permits_request r View).
Proof. rewrite <- !choice_exact. unfold attempt; destruct (choose r) as [|[]]; cbn; intuition congruence. Qed.

(* Only a singleton request can bind a path. Admission is not evidence that
   the member will open: the attachment still owns that decision. *)
Definition bind_path {P} v w c x (paths:list P) :=
  match paths with [p] => match choose (Req v w c x true) with
                         | Allow m => Some (p,m) | Reject _ => None end
                 | _ => None end.
Theorem named_exact {P} v w c x (paths:list P) p m :
  bind_path v w c x paths=Some(p,m) <-> paths=[p] /\ permits_request (Req v w c x true) m.
Proof. destruct paths as [|a [|b rest]]; cbn [bind_path]; try (split;[discriminate|intros [H _];discriminate]).
 rewrite <- choice_exact. destruct (choose _) as [why|m']; split; try discriminate; try congruence.
 - intros [_ H];discriminate.
 - inversion 1;auto.
 - intros [H G];inversion H;inversion G;reflexivity. Qed.
Definition acquire {P V} (open:opener->P->option V) v w c x (paths:list P) :=
  match bind_path v w c x paths with
  | Some(p,m) => let '(o,k):=dispatch m in option_map (fun view=>(view,k)) (open o p)
  | None => None end.
Theorem mounted_exact {P V} (open:opener->P->option V) v w c x p view k :
  acquire open v w c x [p]=Some(view,k) <->
    (v=true /\ w=false /\ c=false /\ x=false /\ open ReadNamespace p=Some view /\ k=KernelRO) \/
    (v=false /\ w=true /\ c=false /\ x=false /\ open WriteNamespace p=Some view /\ k=KernelRW).
Proof. destruct v,w,c,x;cbn [acquire bind_path choose policy decide answer remote extra read_only editing single xorb dispatch];
 destruct (open ReadNamespace p), (open WriteNamespace p); simpl; intuition congruence. Qed.
