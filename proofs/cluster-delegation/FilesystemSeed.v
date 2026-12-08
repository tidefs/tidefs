(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.

(* The recovered flat namespace is sorted by name and inode respectively.
   A hard link adds a name row, not another inode or another copy of bytes.
   Physical references and generations do not enter the logical transcript. *)
Record file := File { inode : nat; data : list nat; placement : nat }.
Record member := Member {
  pool : nat; dataset : nat; names : list (list nat * nat);
  files : list file; physical_root : nat
}.
Definition transcript m :=
  (pool m, dataset m, names m, map (fun f => (inode f, data f)) (files m)).
Definition inspect locked canonical verified complete m :=
  if locked && canonical && verified && complete then Some (transcript m) else None.

Theorem report_exact locked canonical verified complete m report :
  inspect locked canonical verified complete m = Some report <->
  locked = true /\ canonical = true /\ verified = true /\ complete = true /\
  transcript m = report.
Proof.
  unfold inspect. destruct locked, canonical, verified, complete;
    cbn [andb]; split.
  all: try solve [intros (_ & _ & _ & _ & <-); reflexivity].
  all: intros H; try discriminate.
  all: try (injection H as <-; repeat split; reflexivity).
  all: intuition discriminate.
Qed.

Definition rehouse m root relocate :=
  Member (pool m) (dataset m) (names m)
    (map (fun f => File (inode f) (data f) (relocate (placement f))) (files m)) root.
Theorem placement_independent m root relocate :
  transcript (rehouse m root relocate) = transcript m.
Proof. unfold transcript, rehouse; simpl. rewrite map_map. reflexivity. Qed.

Theorem equal_report_binds_namespace_and_bytes a b id :
  inspect true true true true a = Some id -> inspect true true true true b = Some id ->
  pool a = pool b /\ dataset a = dataset b /\ names a = names b /\
  map (fun f => (inode f, data f)) (files a) = map (fun f => (inode f, data f)) (files b).
Proof. simpl. unfold transcript. intros H G. injection H as H. injection G as G. rewrite <- H in G.
  now injection G. Qed.
