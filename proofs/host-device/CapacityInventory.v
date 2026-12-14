(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool.
Import ListNotations.
Local Open Scope N_scope.
(* Directory names are unique in sysfs. A whole-disk name must be the exact
   canonical spelling of its ID. Observe the block node inside the two sysfs
   sequence reads. Sequence numbers are boot-unique for disk incarnations. *)
Record observation := Sample { block_node:bool; node_major:N; node_minor:N;
 sys_major:N; sys_minor:N; before:N; after:N }.
Inductive gate := Block | Major | Minor | Nonzero | Stable.
Definition gates := [Block;Major;Minor;Nonzero;Stable].
Definition check s g := match g with Block=>block_node s | Major=>node_major s=?sys_major s
 | Minor=>node_minor s=?sys_minor s | Nonzero=>negb(before s=?0) | Stable=>before s=?after s end.
Definition keep s := forallb (check s) gates.
Theorem keep_exact s : keep s=true <-> block_node s=true /\ node_major s=sys_major s /\
 node_minor s=sys_minor s /\ before s<>0 /\ before s=after s.
Proof. unfold keep,gates;cbn [forallb check];rewrite !andb_true_iff,!N.eqb_eq,negb_true_iff,N.eqb_neq;tauto. Qed.
Corollary no_mixed_incarnation s : before s<>after s -> keep s=false.
Proof. intro H;destruct (keep s) eqn:E;[apply keep_exact in E;tauto|reflexivity]. Qed.
Section Inventory.
 Context {name:Type} (canonical:N->name).
 Variable rows:list (name*N).
 Theorem unique_ids : NoDup(map fst rows) -> Forall (fun row=>fst row=canonical(snd row)) rows -> NoDup(map snd rows).
 Proof. induction rows as [|[key id] tail IH];cbn;intros D C;[constructor|].
 inversion D as [|? ? Not Dup];subst. inversion C as [|? ? Eq Rest];subst.
 constructor;[|apply IH;assumption]. intro InId;apply Not. apply in_map_iff in InId;destruct InId as [[k n] [E InRow]];cbn in E;subst.
 rewrite Forall_forall in Rest;specialize(Rest _ InRow);cbn in *;apply in_map_iff;exists(k,id);cbn;split;congruence. Qed.
End Inventory.

(* A row may be omitted only if the whole disk disappeared or its sequence
   changed. A missing attribute on the same disk is an inventory error. *)
Definition retirement {A B:Type} (absent:B) (different:A->A->B) first (last:option A) :=
 match last with None => absent | Some n => different first n end.
Definition retired := retirement true (fun first n => negb (first =? n)).
Lemma retired_exact first last : retired first last=true <->
 last=None \/ exists n, last=Some n /\ first<>n.
Proof. destruct last as [n|];cbn.
 - rewrite negb_true_iff,N.eqb_neq. split;[intro H;right;exists n;auto|].
   intros [H|[k [H D]]];[discriminate|injection H as E;now subst].
 - intuition.
Qed.
Inductive row := Omitted | Accepted (id:N) | Failed.
Definition observed first last (value:option N) := if retired first last then Omitted else
 match value with None=>Failed | Some id=>Accepted id end.
Fixpoint inventory rows : option (list N) := match rows with
 | [] => Some [] | Omitted::xs => inventory xs | Failed::_ => None
 | Accepted n::xs => option_map (cons n) (inventory xs) end.
Lemma refuses_partial rows : In Failed rows -> inventory rows=None.
Proof. induction rows as [|r xs IH];simpl;[tauto|]. destruct r;cbn;
 intros [H|H];try discriminate;try reflexivity;now rewrite IH. Qed.
Lemma stable_failure first xs : inventory (observed first (Some first) None::xs)=None.
Proof. unfold observed,retired,retirement;now rewrite N.eqb_refl. Qed.

(* An empty inventory still has a message to write. A completed scan does
   not make a failed or partially delivered stdout report successful. *)
Definition report_completed rows written flushed :=
  match inventory rows with
  | Some _ => written && flushed
  | None => false
  end.

Theorem report_success_requires_scan_and_delivery rows written flushed :
  report_completed rows written flushed = true ->
  (exists disks, inventory rows = Some disks) /\ written = true /\ flushed = true.
Proof.
  unfold report_completed. destruct (inventory rows) as [disks|]; [|discriminate].
  rewrite andb_true_iff. intros [W F]. split; [now exists disks|auto].
Qed.

Print Assumptions report_success_requires_scan_and_delivery.
