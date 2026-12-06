(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String ZArith Arith Lia.
Import ListNotations.
(* Trusted PID 1 emits these observations; the host checks the real backend,
   QEMU exit and diagnostic stream separately. Not a model of Linux or QEMU. *)
Inductive mark := MountedRo | Refused | Missing | Matched | CatMatched | DenseSeek | Synced | Listed | NoKey | Space | Names | DirSynced | Access | Unmounted | GuestOk | Invalid.
Definition expected := [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk].
Definition eq_mark (x y:mark) : {x=y}+{x<>y}. Proof. decide equality. Defined.
Definition same xs := if list_eq_dec eq_mark xs expected then true else false.
Definition accept xs backend qemu quiet := same xs && backend && qemu && quiet.
Theorem pass_exact xs b q d : accept xs b q d=true <-> xs=expected /\ b=true /\ q=true /\ d=true.
Proof. unfold accept,same;destruct(list_eq_dec eq_mark xs expected);destruct b,q,d;cbn;intuition congruence. Qed.
Theorem exit_not_enough : accept [] true true true=false. Proof. reflexivity. Qed.
Theorem unknown_rejected xs b q d : In Invalid xs -> accept xs b q d=false.
Proof. intros H;destruct(accept xs b q d) eqn:E;auto. apply pass_exact in E as [-> _];cbn in H;intuition discriminate. Qed.
Theorem without_cat_not_enough : accept [MountedRo;Refused;Missing;Matched;DenseSeek;Synced;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_miss_not_enough : accept [MountedRo;Refused;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem miss_after_read_not_enough : accept [MountedRo;Refused;Matched;Missing;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_seek_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;Synced;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_file_sync_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_list_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_no_key_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_space_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_names_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_dir_sync_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;Names;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_access_not_enough : accept [MountedRo;Refused;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;Names;DirSynced;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
Theorem without_refusals_not_enough : accept [MountedRo;Missing;Matched;CatMatched;DenseSeek;Synced;Listed;NoKey;Space;Names;DirSynced;Access;Unmounted;GuestOk] true true true=false.
Proof. reflexivity. Qed.
(* libc reports open failure as -1; Linux ENOENT is 2. A stale errno
   after a successful open must never pass. No other error counts. *)
Inductive miss_check := FailedOpen | NoEntry.
Definition miss_checks := [FailedOpen;NoEntry].
Definition observation_of_open fd err check := match check with FailedOpen=>Z.eqb fd (-1)|NoEntry=>Z.eqb err 2 end.
Definition missing fd err := forallb (observation_of_open fd err) miss_checks.
Theorem missing_exact fd err : missing fd err=true <-> fd=(-1)%Z /\ err=2%Z.
Proof. unfold missing;cbn [miss_checks forallb observation_of_open];rewrite Bool.andb_true_r,Bool.andb_true_iff,!Z.eqb_eq;reflexivity. Qed.
Inductive condition := Trace | Backend | Qemu | Quiet.
Definition conditions := [Trace;Backend;Qemu;Quiet].
Definition observation xs b q d c := match c with Trace=>same xs|Backend=>b|Qemu=>q|Quiet=>d end.
Theorem conditions_exact xs b q d : forallb (observation xs b q d) conditions=accept xs b q d.
Proof. unfold accept;cbn [conditions forallb observation];destruct (same xs),b,q,d;reflexivity. Qed.
Open Scope string_scope.
Definition label m := match m with MountedRo=>"ro-mounted"|Refused=>"mutations-erofs"|Missing=>"open-enoent"|Matched=>"bytes-matched"|CatMatched=>"cat-matched"|DenseSeek=>"seek-matched"|Synced=>"file-synced"|Listed=>"xattrs-empty"|NoKey=>"xattr-enodata"|Space=>"space-matched"|Names=>"names-matched"|DirSynced=>"dir-synced"|Access=>"access-matched"|Unmounted=>"unmounted"|GuestOk=>"guest-ok"|Invalid=>"invalid" end.
Definition quoted m := """"++label m++"""".
Redirect "probe-trace" Eval vm_compute in ("["++String.concat ", " (List.map quoted expected)++"]").

Definition field c := match c with Trace=>"marks.eq(EXPECTED)"|Backend=>"backend"|Qemu=>"qemu"|Quiet=>"quiet" end.
Redirect "probe-accept" Eval vm_compute in (String.concat " && " (List.map field conditions)).

Definition render_miss c := match c with FailedOpen=>"fd == -1"|NoEntry=>"error == ENOENT" end.
Redirect "probe-missing" Eval vm_compute in ("static int is_missing(int fd, int error) { return " ++ String.concat " && " (List.map render_miss miss_checks) ++ "; }").

(* One reported free count must equal the host's independently recovered
   count in addition to the complete milestone trace. *)
Definition with_space xs b q d (expected actual:list nat) :=
 accept xs b q d && if list_eq_dec Nat.eq_dec actual expected then true else false.
Theorem pass_with_space xs b q d n actual : with_space xs b q d [n] actual=true <->
 xs=MountProbe.expected /\ b=true /\ q=true /\ d=true /\ actual=[n].
Proof. unfold with_space;rewrite Bool.andb_true_iff,pass_exact;destruct(list_eq_dec _ _ _);intuition congruence. Qed.

(* The small, fixed fixture admits a collision-free comparison. Read one byte
   past the expected end, so an appended suffix cannot be mistaken for EOF. *)
Definition capture {A:Type} n (bytes:list A) := firstn (S n) bytes.
Lemma capture_complete {A} n (xs:list A) : List.length (capture n xs)=n ->
 List.length xs=n /\ capture n xs=xs.
Proof. unfold capture;rewrite firstn_length;intro H.
 destruct (le_dec (List.length xs) (S n)).
 - rewrite Nat.min_r in H by assumption. split;[exact H|apply firstn_all2;assumption].
 - rewrite Nat.min_l in H by lia. lia.
Qed.
Definition agrees n (a b:list nat) := Nat.eqb (List.length a) n &&
 if list_eq_dec Nat.eq_dec a b then true else false.
Theorem agrees_exact n a b : agrees n a b=true <-> List.length a=n /\ a=b.
Proof. unfold agrees;rewrite Bool.andb_true_iff,Nat.eqb_eq;destruct(list_eq_dec Nat.eq_dec a b);intuition congruence. Qed.
Theorem bounded_exact n a b : agrees n (capture n a) (capture n b)=true <-> List.length a=n /\ a=b.
Proof. rewrite agrees_exact. split.
 - intros [L E]. pose proof (capture_complete n a L) as [A1 A2].
   rewrite E in L. pose proof (capture_complete n b L) as [_ B2]. intuition congruence.
 - intros [L <-]. unfold capture;rewrite firstn_all2 by lia;auto.
Qed.
Inductive outer_check := PriorEvidence | MemberUnchanged.
Definition both := [PriorEvidence;MemberUnchanged].
Definition verdict prior member := forallb (fun c=>match c with PriorEvidence=>prior|MemberUnchanged=>member end) both.
Theorem final_exact xs backend qemu quiet free report n before after :
 verdict (with_space xs backend qemu quiet [free] report) (agrees n (capture n before) (capture n after))=true <->
 xs=expected /\ backend=true /\ qemu=true /\ quiet=true /\ report=[free] /\ List.length before=n /\ before=after.
Proof. unfold verdict,both;cbn [forallb];rewrite Bool.andb_true_r,Bool.andb_true_iff,pass_with_space,bounded_exact;tauto. Qed.
Inductive image_check := Size | Contents.
Definition image_checks := [Size;Contents].
Definition image_test n (a b:list nat) c := match c with Size=>Nat.eqb (List.length a) n | Contents=>if list_eq_dec Nat.eq_dec a b then true else false end.
Theorem image_checks_exact n a b : forallb (image_test n a b) image_checks=agrees n a b.
Proof. unfold image_checks,agrees;cbn [forallb image_test];rewrite Bool.andb_true_r;reflexivity. Qed.
Definition render_image c := match c with Size=>"before.len() == size"|Contents=>"before == after" end.
Definition render_outer c := match c with PriorEvidence=>"prior"|MemberUnchanged=>"unchanged" end.
Redirect "probe-member" Eval vm_compute in (String.concat " && " (List.map render_image image_checks)).
Redirect "probe-verdict" Eval vm_compute in (String.concat " && " (List.map render_outer both)).

(* Test oracle for cooperating writer imports. The harness must sample the
   first result while PID 1 waits on the mounted filesystem, and the second
   after shutdown and the byte comparison. This does not model OS locking. *)
Inductive lock_stage := Mounted | AfterShutdown.
Inductive writer_result := Busy | Imported | OtherError.
Definition expected_import stage := match stage with Mounted=>Busy|AfterShutdown=>Imported end.
Definition result_eq (a b:writer_result) : {a=b}+{a<>b}. Proof. decide equality. Defined.
Definition import_ok s r := if result_eq r (expected_import s) then true else false.
Theorem import_ok_exact s r : import_ok s r=true <-> r=expected_import s.
Proof. unfold import_ok;destruct(result_eq _ _);intuition congruence. Qed.
Definition guarded_pass held prior unchanged released := import_ok Mounted held && verdict prior unchanged && import_ok AfterShutdown released.
Theorem guarded_exact held prior unchanged released : guarded_pass held prior unchanged released=true <->
 held=Busy /\ prior=true /\ unchanged=true /\ released=Imported.
Proof. unfold guarded_pass,verdict,both;cbn [forallb];rewrite !Bool.andb_true_iff,!import_ok_exact;cbn [expected_import];tauto. Qed.
Open Scope string_scope.
Definition rust_stage s := match s with Mounted=>"LockStage::Mounted"|AfterShutdown=>"LockStage::AfterShutdown" end.
Definition rust_result r := match r with Busy=>"Err(tidefs_local_member::Error::MemberBusy)"|Imported=>"Ok(_)"|OtherError=>"_" end.
Definition lock_arm s := "("++rust_stage s++", "++rust_result (expected_import s)++")".
Redirect "probe-lock" Eval vm_compute in ("matches!((stage, result), "++String.concat " | " (List.map lock_arm [Mounted;AfterShutdown])++")").
