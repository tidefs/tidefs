(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require DirectoryObservation.
Import ListNotations.
Record snapshot := Mount { root:RootCatalog.record; names:list FileBirth.binding }.
(* The Rust printer evaluates these two branches of the same decision. *)
Definition when_same {A : Type} (same : bool) (current : A) :=
  if same then Some current else None.
Section Medium.
Context {S:Type}.
Variables (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N) (id:list N)
 (validate:option S->RootCatalog.record->list Catalog.envelope->option S).
Local Abbreviation part d r := (FileBirth.part_at hash d ctx size id r).
Local Abbreviation recover d := (SelectedFile.recover hash d ctx size validate).
Definition open_snapshot d retained := match recover d retained with Some v=>let r:=SelectedFile.source v in
 match part d r with Some f=>Some(Mount r (DirectoryObservation.bindings f))|None=>None end|None=>None end.
(* Later media may differ. Never run root selection or try another record
   here: read through the catalog placement that open actually validated. *)
Definition agree {A:Type} (eqd:forall a b:A,{a=b}+{a<>b}) (cached current:A) := when_same (if eqd cached current then true else false) current.
Definition read_names d snap := match part d (root snap) with Some f=>agree (list_eq_dec FileBirth.eqbind) (names snap) (DirectoryObservation.bindings f)|None=>None end.
Lemma accepted d snap ns : read_names d snap=Some ns <-> names snap=ns /\ exists f,part d (root snap)=Some f /\ DirectoryObservation.bindings f=ns.
Proof. unfold read_names,agree,when_same;destruct (part d _) as [f|];[destruct (list_eq_dec _ _ _)|];split;try discriminate;try (intros (E&g&K&G);congruence);intros [= <-];split;auto;exists f;auto. Qed.
Lemma linked d r f : part d r=Some f -> LinkedRows.gate (Row.revision(FileBirth.dr f)) (FileBirth.ds f) (FileBirth.ir f)=true.
Proof. unfold FileBirth.part_at;destruct (RootCatalog.load _ _ _ _ _) as [es|];try discriminate;destruct (Catalog.lookup id es) as [env|];try discriminate;destruct (NamespacePath.fs_link _ env) as [m|];try discriminate;destruct (NamespacePath.tables _ _ _ _ _ m) as [[a t]|];try discriminate;destruct (NamespacePath.leaf_rows hash d (RootCatalog.who ctx) size id NamespacePath.Directory a),(NamespacePath.leaf_rows hash d (RootCatalog.who ctx) size id NamespacePath.Inodes t);try discriminate;destruct (LinkedRows.gate _ _ _) eqn:G;try discriminate;intros [= <-];exact G. Qed.
Theorem mounted d pre tip snap : open_snapshot d (pre++[tip])=Some snap -> root snap=tip /\ exists v f,recover d (pre++[tip])=Some v /\ SelectedFile.source v=tip /\ part d tip=Some f /\ names snap=DirectoryObservation.bindings f /\ forall q,DirectoryObservation.answer q (names snap)=option_map CrashFileView.inode (SelectedFile.edge hash d ctx size v id q).
Proof. unfold open_snapshot;destruct (recover _ _) as [v|] eqn:V;try discriminate;pose proof (SelectedFile.last_view _ _ _ _ _ _ _ _ V) as (R&C);rewrite R;destruct (part _ _) as [f|] eqn:F;try discriminate;intros [= <-];split;auto;exists v,f;repeat split;auto;intro q;rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ R C F);apply DirectoryObservation.binds_edge;eapply linked;exact F. Qed.
Theorem answers_both d now pre tip snap ns : open_snapshot d (pre++[tip])=Some snap -> read_names now snap=Some ns -> exists v f,recover d (pre++[tip])=Some v /\ part now tip=Some f /\ forall q,DirectoryObservation.answer q ns=option_map CrashFileView.inode (SelectedFile.edge hash d ctx size v id q) /\ DirectoryObservation.answer q ns=option_map CrashFileView.inode (FileBirth.lookup id q f).
Proof. intros O A;apply mounted in O as (R&v&old&V&_&_&_&AtOpen);apply accepted in A as (N&f&F&B);rewrite R in F;exists v,f;repeat split;auto;[rewrite <-N;auto|rewrite <-B;apply DirectoryObservation.binds_edge;eapply linked;exact F]. Qed.
Theorem cannot_fall_back d snap : part d (root snap)=None -> read_names d snap=None.
Proof. unfold read_names;now intros ->. Qed.
End Medium.
