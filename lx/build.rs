use std::{error::Error, io, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
   println!("cargo:rerun-if-changed=build.rs");
   println!("cargo:rerun-if-changed=../../.jj/repo/op_heads/heads");

   let output = Command::new("jj")
      .args([
         "log",
         "-r",
         "@",
         "--no-graph",
         "-T",
         "with(change_id.shortest(4), commit_id.shortest(6), |change, commit| \"[\" ++ change.prefix() ++ change.rest() ++ \" (\" ++ commit.prefix() ++ commit.rest() ++ \")]\")",
      ])
      .output();

   let version = match output {
      Ok(output) if output.status.success() => String::from_utf8(output.stdout)?,
      Ok(output) => {
         return Err(
            io::Error::other(format!(
               "`jj log` failed with {}: {}",
               output.status,
               String::from_utf8_lossy(&output.stderr).trim(),
            ))
            .into(),
         );
      }
      Err(error) if error.kind() == io::ErrorKind::NotFound => {
         println!("cargo:warning=`jj` unavailable; using Git commit SHA for LX_VERSION");
         let output = Command::new("git")
            .args(["rev-parse", "--short=8", "HEAD"])
            .output()?;

         if !output.status.success() {
            return Err(
               io::Error::other(format!(
                  "`git rev-parse` failed with {}: {}",
                  output.status,
                  String::from_utf8_lossy(&output.stderr).trim(),
               ))
               .into(),
            );
         }

         format!("[<git> ({})]", String::from_utf8(output.stdout)?.trim())
      }
      Err(error) => return Err(error.into()),
   };

    let version = version.trim();
   if version.is_empty() {
      return Err(io::Error::other("`jj log` returned an empty version").into());
   }

   println!("cargo:rustc-env=LX_VERSION={version}");
   Ok(())
}
