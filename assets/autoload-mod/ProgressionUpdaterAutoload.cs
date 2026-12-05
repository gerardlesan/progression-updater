using System;
using System.IO;
using Verse;

namespace ProgressionUpdaterAutoload
{
    /// <summary>
    /// Minimal one-shot autoload helper for Progression Updater.
    /// When Config/ProgressionUpdaterAutoload.txt exists at startup, deletes it
    /// and queues loading the named .rws save file once RimWorld reaches the main menu.
    /// </summary>
    [StaticConstructorOnStartup]
    public static class AutoloadBootstrap
    {
        private const string TriggerFileName = "ProgressionUpdaterAutoload.txt";

        static AutoloadBootstrap()
        {
            try
            {
                string triggerPath = Path.Combine(GenFilePaths.ConfigFolderPath, TriggerFileName);
                if (!File.Exists(triggerPath))
                {
                    return;
                }

                string raw = File.ReadAllText(triggerPath);
                try
                {
                    File.Delete(triggerPath);
                }
                catch (Exception ex)
                {
                    Log.Warning("[ProgressionUpdaterAutoload] Could not remove trigger file: " + ex.Message);
                }

                string saveName = (raw ?? string.Empty).Trim();
                if (saveName.EndsWith(".rws", StringComparison.OrdinalIgnoreCase))
                {
                    saveName = saveName.Substring(0, saveName.Length - 4);
                }
                if (string.IsNullOrEmpty(saveName))
                {
                    return;
                }

                string filePath = GenFilePaths.FilePathForSavedGame(saveName);
                if (!File.Exists(filePath))
                {
                    Log.Warning("[ProgressionUpdaterAutoload] Save file not found: " + saveName);
                    return;
                }

                Log.Message("[ProgressionUpdaterAutoload] Queuing save load: " + saveName);
                LongEventHandler.QueueLongEvent(
                    delegate
                    {
                        if (Current.ProgramState != ProgramState.Entry)
                        {
                            return;
                        }
                        PreLoadUtility.CheckVersionAndLoad(
                            filePath,
                            ScribeMetaHeaderUtility.ScribeHeaderMode.Map,
                            delegate { GameDataSaveLoader.LoadGame(saveName); }
                        );
                    },
                    null,
                    false,
                    null
                );
            }
            catch (Exception ex)
            {
                Log.Warning("[ProgressionUpdaterAutoload] Startup autoload failed: " + ex);
            }
        }
    }
}
