(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Copy_chain
module U = Unix
exception Mismatch of string
let fail fmt = Printf.ksprintf (fun s -> raise (Mismatch s)) fmt

let run root =
  if Array.length (Sys.readdir root) <> 0 then failwith "scratch directory is not empty";
  let basename k = function Head -> Printf.sprintf "seed-%d" k
    | Last -> Printf.sprintf "seed-%d.last" k | Slot i -> Printf.sprintf "seed-%d.%d" k i in
  let path k p = Filename.concat root (basename k p) in
  let required_stat file = try U.lstat file with U.Unix_error (U.ENOENT,_,_) ->
    fail "%s: expected entry is missing" file in
  let sizes = [|0; 31; 4097; 4097; 8193|] in
  let keys = Array.length sizes in
  let previous = Array.make keys None in
  for round = 0 to 4 do
    let depth = Array.make keys 0 in
    (* Tag the input independently of disk. Equal-length chains and an old
       .last must not substitute for the intended generation's bytes. *)
    let heads = Array.mapi (fun k n -> String.init n (fun i ->
      Char.chr ((97*k + 53*round + 29*i + i/251) mod 256))) sizes in
    Array.iteri (fun k bytes ->
      let flags = [Open_wronly; Open_binary] @
        (if round = 0 then [Open_creat; Open_excl] else [Open_trunc]) in
      Out_channel.with_open_gen flags 0o600 (path k Head) (fun f -> output_string f bytes)) heads;
    let observe () =
      let entries = ref [] in
      let check k p = match image heads.(k) previous.(k) depth.(k) p with
        | None -> () (* directory comparison below also checks all unexpected names *)
        | Some want ->
            entries := basename k p :: !entries;
            let file = path k p and n = String.length want in
            let stat = required_stat file in
            if stat.st_kind <> U.S_REG || stat.st_size <> n then fail "%s: expected regular file, %d bytes" file n;
            In_channel.with_open_bin file (fun f ->
              if In_channel.really_input_string f n <> Some want || In_channel.input_char f <> None then
                fail "%s: wrong bytes in round %d" file round) in
      Array.iteri (fun k n -> check k Head; check k Last; for i=0 to n-1 do check k (Slot i) done) depth;
      if List.sort String.compare !entries <> List.sort String.compare (Array.to_list (Sys.readdir root)) then
        fail "unexpected directory entries in round %d" round in
    let act k = function
      | Copy (s,t) -> let src = path k s and dst = path k t in
          (try ignore (U.lstat dst); fail "copy destination already exists: %s" dst
           with U.Unix_error (U.ENOENT,_,_) -> ());
          let child = U.create_process "cp" [|"cp";src;dst|] U.stdin U.stdout U.stderr in
          if snd (U.waitpid [] child) <> U.WEXITED 0 then failwith (Printf.sprintf "copy command failed: %s to %s" src dst);
          if (required_stat dst).st_kind <> U.S_REG then fail "%s: successful copy did not create a regular file" dst
      | Move (s,t) -> U.rename (path k s) (path k t)
      | Remove s -> U.unlink (path k s) in
    observe ();
    let random = Random.State.make [|round; 1|] in
    for _i=1 to 200 do
      (* Keep one chain untouched each round to exercise retention of .last. *)
      let k = (round + 1 + Random.State.int random (keys-1)) mod keys in
      act k (extend depth.(k)); depth.(k) <- depth.(k)+1
    done;
    observe ();
    Array.iteri (fun k n -> List.iter (act k) (finish n);
      previous.(k) <- next_tail heads.(k) previous.(k) n; depth.(k) <- 0) depth;
    observe ()
  done;
  Array.iteri (fun k last -> U.unlink (path k Head);
    Option.iter (fun _ -> U.unlink (path k Last)) last) previous

let () = try
  if Array.length Sys.argv <> 2 then failwith "usage: observe-copies SCRATCH_DIRECTORY";
  run Sys.argv.(1);
  print_endline "generic/001 copy-chain projection matched: 5 rounds, 1000 interleaved copies"
with Mismatch msg -> prerr_endline msg; exit 42
